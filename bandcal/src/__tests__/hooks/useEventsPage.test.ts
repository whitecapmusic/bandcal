import { describe, it, expect, vi, beforeEach } from 'vitest';
import React from 'react';
import { renderHook, act, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { useEventsPage } from '@/hooks/useEventsPage';
import { showApiError } from '@/lib/errors';
import { loadErrorId } from '@/lib/loadErrorId';
import { SettingsProvider } from '@/hooks/useSettings';
import { mockEvent, mockMember, mockBlocker } from '@/__tests__/fixtures/fixtures';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false }),
}));
// We need to mock the api module to control listEvents/getEventMembersBatch/
// listBlockers/listMembers responses (D-06a regression guard).
const mockListEvents = vi.fn();
const mockGetEventMembersBatch = vi.fn();
const mockListBlockers = vi.fn();
const mockListMembers = vi.fn();
const mockGetConflictsForEvents = vi.fn();
const mockGetSendStatusesBatch = vi.fn();

/** Promise, der erst durch resolve()/reject() von aussen aufgeloest wird. */
function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      listEvents: (...args: unknown[]) => mockListEvents(...args) as Promise<unknown>,
      getEventMembersBatch: (...args: unknown[]) =>
        mockGetEventMembersBatch(...args) as Promise<unknown>,
      listBlockers: (...args: unknown[]) => mockListBlockers(...args) as Promise<unknown>,
      listMembers: (...args: unknown[]) => mockListMembers(...args) as Promise<unknown>,
      getConflictsForEvents: (...args: unknown[]) =>
        mockGetConflictsForEvents(...args) as Promise<unknown>,
      getSendStatusesBatch: (...args: unknown[]) =>
        mockGetSendStatusesBatch(...args) as Promise<unknown>,
    },
  };
});

function wrapper({ children }: { children: React.ReactNode }) {
  return React.createElement(
    MemoryRouter,
    null,
    React.createElement(SettingsProvider, null, children),
  );
}

describe('useEventsPage', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mockListEvents.mockResolvedValue([mockEvent]);
    mockGetEventMembersBatch.mockResolvedValue({ '1': [1, 2] });
    mockListBlockers.mockResolvedValue([mockBlocker]);
    mockListMembers.mockResolvedValue([mockMember]);
    mockGetConflictsForEvents.mockResolvedValue([]);
    mockGetSendStatusesBatch.mockResolvedValue({});
  });

  it('D-06a: preserves previous memberMap when a later batch load fails, without early-returning before blockers/members load (L-7)', async () => {
    // Arrange — initial successful load populates memberMap
    const { result } = renderHook(() => useEventsPage(), { wrapper });

    await waitFor(() => {
      expect(result.current.memberMap).toEqual({ 1: [1, 2] });
    });
    expect(result.current.blockers).toEqual([mockBlocker]);
    expect(result.current.members).toEqual([mockMember]);

    // Act — reload with a rejecting batch call
    mockGetEventMembersBatch.mockRejectedValueOnce(new Error('network down'));
    mockListBlockers.mockClear();
    mockListMembers.mockClear();

    await act(async () => {
      await result.current.loadEvents();
    });

    // Assert — memberMap keeps its previous value; it must never collapse to {}
    expect(result.current.memberMap).toEqual({ 1: [1, 2] });
    // Landmine L-7: blockers/members must still be fetched, no early return in the catch path
    expect(mockListBlockers).toHaveBeenCalledTimes(1);
    expect(mockListMembers).toHaveBeenCalledTimes(1);
  });

  it('WR-02: after a successful batch a memberless event is known-empty ([]), after a failed first batch it is unknown (undefined)', async () => {
    // The backend batch omits events without members.
    mockListEvents.mockResolvedValue([mockEvent, { ...mockEvent, id: 2 }]);
    mockGetEventMembersBatch.mockResolvedValue({ '1': [1, 2] });
    const ok = renderHook(() => useEventsPage(), { wrapper });
    await waitFor(() => {
      expect(ok.result.current.memberMap[1]).toEqual([1, 2]);
    });
    expect(ok.result.current.memberMap[2]).toEqual([]);

    mockGetEventMembersBatch.mockRejectedValue(new Error('network down'));
    const failed = renderHook(() => useEventsPage(), { wrapper });
    await waitFor(() => {
      expect(failed.result.current.events).toHaveLength(2);
    });
    expect(failed.result.current.memberMap[1]).toBeUndefined();
    expect(failed.result.current.memberMap[2]).toBeUndefined();
  });

  it('starts all follow-up loads before any resolves (PERF-01)', async () => {
    const events = deferred<unknown[]>();
    const members = deferred<Record<string, number[]>>();
    const conflicts = deferred<unknown[]>();
    const statuses = deferred<Record<string, unknown>>();
    const blockers = deferred<unknown[]>();
    const memberList = deferred<unknown[]>();
    mockListEvents.mockReturnValue(events.promise);
    mockGetEventMembersBatch.mockReturnValue(members.promise);
    mockGetConflictsForEvents.mockReturnValue(conflicts.promise);
    mockGetSendStatusesBatch.mockReturnValue(statuses.promise);
    mockListBlockers.mockReturnValue(blockers.promise);
    mockListMembers.mockReturnValue(memberList.promise);

    renderHook(() => useEventsPage(), { wrapper });

    // blockers + members need no ids: they start while listEvents is still pending
    await waitFor(() => {
      expect(mockListEvents).toHaveBeenCalled();
    });
    expect(mockListBlockers).toHaveBeenCalledTimes(1);
    expect(mockListMembers).toHaveBeenCalledTimes(1);
    expect(mockGetEventMembersBatch).not.toHaveBeenCalled();

    // After listEvents resolves, ALL three id-based batches start although none has resolved
    await act(async () => {
      events.resolve([mockEvent]);
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(mockGetEventMembersBatch).toHaveBeenCalledWith([mockEvent.id]);
      expect(mockGetConflictsForEvents).toHaveBeenCalledWith([mockEvent.id]);
      expect(mockGetSendStatusesBatch).toHaveBeenCalledWith([mockEvent.id]);
    });

    // cleanup: let everything settle so no pending state updates leak out of the test
    await act(async () => {
      members.resolve({});
      conflicts.resolve([]);
      statuses.resolve({});
      blockers.resolve([]);
      memberList.resolve([]);
      await Promise.resolve();
    });
  });

  it('makes no batch calls for an empty event list', async () => {
    mockListEvents.mockResolvedValue([]);

    const { result } = renderHook(() => useEventsPage(), { wrapper });

    await waitFor(() => {
      expect(result.current.members).toEqual([mockMember]);
    });
    expect(mockGetEventMembersBatch).not.toHaveBeenCalled();
    expect(mockGetConflictsForEvents).not.toHaveBeenCalled();
    expect(mockGetSendStatusesBatch).not.toHaveBeenCalled();
    expect(showApiError).not.toHaveBeenCalled();
  });

  it('one failing follow-up load does not cancel the others and keeps its own error context (PERF-01)', async () => {
    mockGetConflictsForEvents.mockRejectedValue(new Error('conflicts down'));
    mockGetSendStatusesBatch.mockResolvedValue({ '1': { sent: true } });

    const { result } = renderHook(() => useEventsPage(), { wrapper });

    await waitFor(() => {
      expect(showApiError).toHaveBeenCalledWith(
        expect.any(Error),
        'Konflikte konnten nicht geladen werden',
        { id: loadErrorId(new Error('conflicts down')) },
      );
    });
    await waitFor(() => {
      expect(result.current.memberMap).toEqual({ 1: [1, 2] });
      expect(result.current.sendStatusMap.size).toBe(1);
    });
    expect(result.current.conflictMap.size).toBe(0);
    expect(showApiError).toHaveBeenCalledTimes(1);
  });

  it('only the newest of two overlapping loadEvents calls sets state (T-05-12)', async () => {
    const { result } = renderHook(() => useEventsPage(), { wrapper });
    await waitFor(() => {
      expect(result.current.memberMap).toEqual({ 1: [1, 2] });
    });

    // call A passes listEvents but hangs on the shared await (members batch pending)
    const slowMembers = deferred<Record<string, number[]>>();
    mockGetEventMembersBatch.mockReturnValueOnce(slowMembers.promise);
    let aDone!: Promise<unknown>;
    await act(async () => {
      aDone = result.current.loadEvents();
      await Promise.resolve();
    });
    await waitFor(() => {
      expect(mockGetEventMembersBatch).toHaveBeenCalledTimes(2);
    });

    // call B (newer) completes with different data
    mockGetEventMembersBatch.mockResolvedValueOnce({ '1': [9] });
    await act(async () => {
      await result.current.loadEvents();
    });
    expect(result.current.memberMap).toEqual({ 1: [9] });

    // stale call A finishes late: the loadSeqRef check after the shared await must stop it
    await act(async () => {
      slowMembers.resolve({ '1': [7, 7] });
      await aDone;
    });
    expect(result.current.memberMap).toEqual({ 1: [9] });
  });
});
