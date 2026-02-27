import { describe, it, expect, vi } from 'vitest';
import { renderHook, act } from '@testing-library/react';
import { useModalForm } from '@/hooks/useModalForm';

// Mock showApiError to verify it gets called on failure
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

import { showApiError } from '@/lib/errors';

describe('useModalForm', () => {
  it('should initialize with saving=false and saveError=null', () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();

    // Act
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Assert
    expect(result.current.saving).toBe(false);
    expect(result.current.saveError).toBeNull();
  });

  it('should set saving=true during submit and reset after', async () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert — saving should be false after completion
    expect(result.current.saving).toBe(false);
  });

  it('should call onSuccess after successful submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(onSuccess).toHaveBeenCalledOnce();
  });

  it('should set saveError on failed submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockRejectedValue('DB error');
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(result.current.saveError).toBe('DB error');
  });

  it('should call showApiError on failed submit', async () => {
    // Arrange
    vi.mocked(showApiError).mockClear();
    const onSubmit = vi.fn().mockRejectedValue('DB error');
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Termin speichern' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(showApiError).toHaveBeenCalledWith('DB error', 'Termin speichern');
  });

  it('should not call onSuccess on failed submit', async () => {
    // Arrange
    const onSubmit = vi.fn().mockRejectedValue(new Error('fail'));
    const onSuccess = vi.fn();
    const { result } = renderHook(() =>
      useModalForm({ onSubmit, onSuccess, errorContext: 'Test context' }),
    );

    // Act
    await act(async () => {
      await result.current.handleSubmit();
    });

    // Assert
    expect(onSuccess).not.toHaveBeenCalled();
  });
});
