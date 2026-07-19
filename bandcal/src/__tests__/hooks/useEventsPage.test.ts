import { describe, it, expect, vi, beforeEach } from 'vitest';
import React from 'react';
import { renderHook, act, waitFor } from '@testing-library/react';
import { MemoryRouter } from 'react-router';
import { useEventsPage } from '@/hooks/useEventsPage';
import { SettingsProvider } from '@/hooks/useSettings';
import { mockEvent, mockMember, mockBlocker } from '@/__tests__/fixtures/fixtures';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// We need to mock the api module to control listEvents/getEventMembersBatch/
// listBlockers/listMembers responses (D-06a regression guard).
const mockListEvents = vi.fn();
const mockGetEventMembersBatch = vi.fn();
const mockListBlockers = vi.fn();
const mockListMembers = vi.fn();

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
});
