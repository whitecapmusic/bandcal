import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { useConflicts } from '@/hooks/useConflicts';
import { mockConflict } from '@/__tests__/fixtures/fixtures';

// We need to mock the api module to control check_conflicts responses
const mockCheckConflicts = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      checkConflicts: (...args: unknown[]) => mockCheckConflicts(...args) as Promise<unknown>,
    },
  };
});

describe('useConflicts', () => {
  beforeEach(() => {
    vi.useFakeTimers();
    mockCheckConflicts.mockReset();
    mockCheckConflicts.mockResolvedValue([]);
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it('should return empty array when startAt is null', () => {
    // Arrange & Act
    const { result } = renderHook(() => useConflicts(null, '2026-03-15T21:00:00.000Z', [1]));

    // Assert
    expect(result.current).toEqual([]);
  });

  it('should return empty array when memberIds is empty', () => {
    // Arrange & Act
    const { result } = renderHook(() =>
      useConflicts('2026-03-15T19:00:00.000Z', '2026-03-15T21:00:00.000Z', []),
    );

    // Assert
    expect(result.current).toEqual([]);
  });

  it('should call checkConflicts after 300ms debounce', () => {
    // Arrange
    mockCheckConflicts.mockResolvedValue([]);
    const startAt = '2026-03-15T19:00:00.000Z';
    const endAt = '2026-03-15T21:00:00.000Z';
    const memberIds = [1];

    // Act
    renderHook(() => useConflicts(startAt, endAt, memberIds));

    // Assert — should not be called immediately
    expect(mockCheckConflicts).not.toHaveBeenCalled();

    // Advance timers by 300ms
    act(() => {
      vi.advanceTimersByTime(300);
    });

    // Assert — now it should have been called
    expect(mockCheckConflicts).toHaveBeenCalledWith(startAt, endAt, memberIds);
  });

  it('should return conflicts from API response', async () => {
    // Arrange
    mockCheckConflicts.mockResolvedValue([mockConflict]);
    const startAt = '2026-03-15T19:00:00.000Z';
    const endAt = '2026-03-15T21:00:00.000Z';

    // Act
    const { result } = renderHook(() => useConflicts(startAt, endAt, [1]));

    // Advance past debounce timer then flush the resolved promise
    await act(async () => {
      vi.advanceTimersByTime(300);
      // Flush microtask queue to allow the .then(setConflicts) to run
      await vi.advanceTimersByTimeAsync(0);
    });

    // Assert
    expect(result.current).toEqual([mockConflict]);
  });

  it('should debounce rapid changes', () => {
    // Arrange
    mockCheckConflicts.mockResolvedValue([]);
    const endAt = '2026-03-15T21:00:00.000Z';

    // Act — render with initial startAt, then rerender with new values rapidly
    const { rerender } = renderHook(({ startAt }) => useConflicts(startAt, endAt, [1]), {
      initialProps: { startAt: '2026-03-15T18:00:00.000Z' },
    });

    // Rapid changes within 300ms
    act(() => {
      vi.advanceTimersByTime(100);
    });
    rerender({ startAt: '2026-03-15T19:00:00.000Z' });

    act(() => {
      vi.advanceTimersByTime(100);
    });
    rerender({ startAt: '2026-03-15T20:00:00.000Z' });

    // Advance past debounce for the final value
    act(() => {
      vi.advanceTimersByTime(300);
    });

    // Assert — only one call with the final value
    expect(mockCheckConflicts).toHaveBeenCalledTimes(1);
    expect(mockCheckConflicts).toHaveBeenCalledWith('2026-03-15T20:00:00.000Z', endAt, [1]);
  });
});
