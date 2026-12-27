/**
 * D-21: Matrix und Kalender bekommen immer die vollstaendige Sperrliste (allBlockers).
 * Die Filter der Liste rechts duerfen niemanden scheinbar frei machen.
 */
import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, renderHook, waitFor } from '@testing-library/react';
import { useSperrterminePage } from '@/hooks/useSperrterminePage';
import { api, type Blocker, type Member } from '@/lib/api';

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listBlockers: vi.fn(),
      listMembers: vi.fn(),
      listEvents: vi.fn(),
      deleteBlocker: vi.fn(),
    },
  };
});

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ triggerFullSync: vi.fn(() => Promise.resolve()) }),
}));

const NOW = '2026-06-15T12:00:00.000Z';

function member(id: number, name: string): Member {
  return {
    id,
    name,
    email: `${name.toLowerCase()}@test.local`,
    role: 'Musiker',
    instrument: null,
    tags: '[]',
    active: 1,
    created_at: '2026-01-01T00:00:00.000Z',
    updated_at: '2026-01-01T00:00:00.000Z',
  };
}

function blocker(id: number, memberId: number, day: string): Blocker {
  return {
    id,
    member_id: memberId,
    start_at: `${day}T00:00:00.000Z`,
    end_at: `${day}T23:59:59.000Z`,
    title: `Sperre ${id}`,
    note: null,
    manager_notes: null,
    all_day: 1,
    feed_uid: null,
    source: 'manual',
    recurrence_group_id: null,
    created_at: '2026-01-01T00:00:00.000Z',
    deletable: 1,
  };
}

const FUTURE_ANNA = blocker(1, 1, '2026-06-20');
const FUTURE_BEN = blocker(2, 2, '2026-06-22');
const PAST_BEN = blocker(3, 2, '2026-06-01');

/** Bestand der Attrappen-Datenbank; jede Abfrage liefert ein neues Array. */
let store: Blocker[] = [];

/** Filtert wie list_blockers im Backend: nach Mitglied und (ohne includePast) nach end_at. */
function queryStore(memberId?: number, includePast?: boolean): Blocker[] {
  return store.filter(
    (b) => (memberId === undefined || b.member_id === memberId) && (includePast || b.end_at >= NOW),
  );
}

const ids = (list: Blocker[]) => list.map((b) => b.id);

async function renderLoaded() {
  const hook = renderHook(() => useSperrterminePage());
  await waitFor(() => expect(hook.result.current.loading).toBe(false));
  return hook;
}

beforeEach(() => {
  store = [FUTURE_ANNA, FUTURE_BEN, PAST_BEN];
  vi.mocked(api.listBlockers)
    .mockReset()
    .mockImplementation((memberId, includePast) =>
      Promise.resolve(queryStore(memberId, includePast)),
    );
  vi.mocked(api.listMembers).mockResolvedValue([member(1, 'Anna'), member(2, 'Ben')]);
  vi.mocked(api.listEvents).mockResolvedValue([]);
  vi.mocked(api.deleteBlocker).mockImplementation((id) => {
    store = store.filter((b) => b.id !== id);
    return Promise.resolve(null as never);
  });
});

describe('useSperrterminePage: gefilterte und vollstaendige Liste (D-21)', () => {
  it('loads the filtered list and the complete list', async () => {
    const { result } = await renderLoaded();

    expect(api.listBlockers).toHaveBeenCalledWith(undefined, false);
    expect(api.listBlockers).toHaveBeenCalledWith(undefined, true);
    expect(ids(result.current.blockers)).toEqual([1, 2]);
    expect(ids(result.current.allBlockers)).toEqual([1, 2, 3]);
  });

  it('member filter narrows the list only, not calendar or matrix data', async () => {
    const { result } = await renderLoaded();

    act(() => result.current.setMemberFilter(1));
    await waitFor(() => expect(ids(result.current.blockers)).toEqual([1]));

    expect(ids(result.current.calendarBlockers)).toEqual([1, 2, 3]);
    expect(ids(result.current.allBlockers)).toEqual([1, 2, 3]);
  });

  it('includePast changes the list only', async () => {
    const { result } = await renderLoaded();

    act(() => result.current.setIncludePast(true));
    await waitFor(() => expect(ids(result.current.blockers)).toEqual([1, 2, 3]));

    expect(ids(result.current.allBlockers)).toEqual([1, 2, 3]);
  });

  it('keeps both lists from the latest load when an older one resolves last', async () => {
    const { result } = await renderLoaded();

    const pending: Array<(list: Blocker[]) => void> = [];
    vi.mocked(api.listBlockers).mockImplementation(
      () => new Promise<Blocker[]>((resolve) => pending.push(resolve)),
    );

    // Getrennte act-Aufrufe, sonst werden beide Wechsel zu einem Ladevorgang gebuendelt.
    act(() => result.current.setMemberFilter(1));
    act(() => result.current.setMemberFilter(2));
    // Je Ladevorgang zwei Abrufe: [gefiltert A, voll A, gefiltert B, voll B]
    expect(pending).toHaveLength(4);
    const [filteredA, fullA, filteredB, fullB] = pending;

    await act(async () => {
      filteredB([blocker(21, 2, '2026-06-20')]);
      fullB([blocker(21, 2, '2026-06-20'), blocker(22, 1, '2026-06-20')]);
      await Promise.resolve();
    });
    await act(async () => {
      filteredA([blocker(11, 1, '2026-06-20')]);
      fullA([blocker(11, 1, '2026-06-20'), blocker(12, 2, '2026-06-20')]);
      await Promise.resolve();
    });

    expect(ids(result.current.blockers)).toEqual([21]);
    expect(ids(result.current.allBlockers)).toEqual([21, 22]);
  });

  it('updates both lists after saving and after deleting', async () => {
    const { result } = await renderLoaded();

    store = [...store, blocker(4, 1, '2026-06-25')];
    await act(() => result.current.handleModalSaved());
    expect(ids(result.current.blockers)).toEqual([1, 2, 4]);
    expect(ids(result.current.allBlockers)).toEqual([1, 2, 3, 4]);

    await act(() => result.current.handlePopupDelete(FUTURE_BEN, false, false));
    expect(ids(result.current.blockers)).toEqual([1, 4]);
    expect(ids(result.current.allBlockers)).toEqual([1, 3, 4]);
  });

  it('is not empty when only past blockers exist', async () => {
    store = [PAST_BEN];
    const { result } = await renderLoaded();

    expect(result.current.isEmpty).toBe(false);
    expect(result.current.blockers).toEqual([]);
    expect(ids(result.current.allBlockers)).toEqual([3]);
  });

  it('is empty without any blocker, even with a member filter set', async () => {
    store = [];
    const { result } = await renderLoaded();
    expect(result.current.isEmpty).toBe(true);

    await act(async () => {
      result.current.setMemberFilter(1);
      await Promise.resolve();
    });

    expect(result.current.memberFilter).toBe(1);
    expect(result.current.isEmpty).toBe(true);
  });

  it('calendarBlockers omits only the members hidden in the legend', async () => {
    const { result } = await renderLoaded();

    act(() => result.current.handleToggleMember(2));

    expect(ids(result.current.calendarBlockers)).toEqual([1]);
    expect(ids(result.current.allBlockers)).toEqual([1, 2, 3]);
  });
});
