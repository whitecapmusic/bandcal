import { describe, it, expect, vi, beforeEach } from 'vitest';
import { showApiError } from '@/lib/errors';

// Mock sonner toast
const mockToastError = vi.fn();
const mockToastCustom = vi.fn();
vi.mock('sonner', () => ({
  toast: {
    error: (...args: unknown[]) => {
      mockToastError(...args);
    },
    custom: (...args: unknown[]) => {
      mockToastCustom(...args);
    },
  },
}));

// Mock ErrorToast component to avoid importing React component in unit test
vi.mock('@/components/ui/ErrorToast', () => ({
  ErrorToast: vi.fn(),
}));

describe('showApiError', () => {
  beforeEach(() => {
    mockToastError.mockClear();
    mockToastCustom.mockClear();
  });

  it('should call toast.error for simple error string without context', () => {
    // Arrange
    const error = 'Something went wrong';

    // Act
    showApiError(error);

    // Assert
    expect(mockToastError).toHaveBeenCalledWith('Something went wrong', { duration: 10000 });
  });

  it('should call toast.custom for error with context and technical details', () => {
    // Arrange — error with colon triggers "hasDetails" detection
    const error = 'SMTP: Connection refused';
    const context = 'E-Mail senden';

    // Act
    showApiError(error, context);

    // Assert
    expect(mockToastCustom).toHaveBeenCalledWith(expect.any(Function), { duration: 10000 });
    expect(mockToastError).not.toHaveBeenCalled();
  });

  it('should handle non-string error via String() conversion', () => {
    // Arrange
    const error = new Error('Database error');

    // Act
    showApiError(error);

    // Assert — String(new Error('Database error')) = 'Error: Database error'
    // This contains a colon but has no context, so it should use toast.error
    expect(mockToastError).toHaveBeenCalledWith('Error: Database error', { duration: 10000 });
  });

  it('should use 10000ms duration for all toast types', () => {
    // Arrange & Act
    showApiError('simple error');

    // Assert
    expect(mockToastError).toHaveBeenCalledWith(
      expect.any(String),
      expect.objectContaining({ duration: 10000 }),
    );
  });
});
