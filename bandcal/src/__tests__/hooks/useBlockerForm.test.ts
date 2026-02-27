import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { useBlockerForm, type UseBlockerFormParams } from '@/hooks/useBlockerForm';
import { mockBlocker, mockMember, mockMemberManager } from '@/__tests__/fixtures/fixtures';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

const members = [mockMember, mockMemberManager];

function makeParams(overrides: Partial<UseBlockerFormParams> = {}): UseBlockerFormParams {
  return {
    open: true,
    onOpenChange: vi.fn(),
    editBlocker: null,
    initialDate: null,
    members,
    onSaved: vi.fn(),
    prefilledMemberId: undefined,
    ...overrides,
  };
}

describe('useBlockerForm', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe('create mode', () => {
    it('should initialize with default values when open=true', async () => {
      // Arrange & Act
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      // Assert
      await waitFor(() => {
        expect(result.current.title).toBe('');
      });
      expect(result.current.allDay).toBe(true);
      expect(result.current.startTime).toBe('09:00');
      expect(result.current.endTime).toBe('18:00');
      expect(result.current.isEdit).toBe(false);
    });

    it('should use initialDate when provided', async () => {
      // Arrange
      const initialDate = new Date(2026, 3, 15); // April 15

      // Act
      const { result } = renderHook(() => useBlockerForm(makeParams({ initialDate })));

      // Assert
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      expect(result.current.startDate!.getFullYear()).toBe(2026);
      expect(result.current.startDate!.getMonth()).toBe(3);
      expect(result.current.startDate!.getDate()).toBe(15);
    });

    it('should pre-select member when prefilledMemberId provided', async () => {
      // Arrange & Act
      const { result } = renderHook(() => useBlockerForm(makeParams({ prefilledMemberId: 1 })));

      // Assert
      await waitFor(() => {
        expect(result.current.selectedMemberIds).toEqual([1]);
      });
    });

    it('should validate empty title on save', async () => {
      // Arrange
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });

      // Act — select a member but leave title empty
      act(() => {
        result.current.toggleMember(1);
      });

      await act(async () => {
        await result.current.handleSave();
      });

      // Assert
      expect(result.current.titleError).toBe('Pflichtfeld');
    });

    it('should validate no members selected on save', async () => {
      // Arrange
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });

      // Act — set title but do not select members
      act(() => {
        result.current.setTitle('Test Blocker');
      });

      await act(async () => {
        await result.current.handleSave();
      });

      // Assert
      expect(result.current.memberError).toBe('Mindestens ein Mitglied auswählen');
    });
  });

  describe('edit mode', () => {
    it('should populate form from editBlocker', async () => {
      // Arrange
      const params = makeParams({ editBlocker: mockBlocker });

      // Act
      const { result } = renderHook(() => useBlockerForm(params));

      // Assert
      await waitFor(() => {
        expect(result.current.title).toBe('Urlaub');
      });
      expect(result.current.isEdit).toBe(true);
      expect(result.current.allDay).toBe(true);
      expect(result.current.selectedMemberIds).toEqual([1]);
    });
  });

  describe('member toggling', () => {
    it('should toggle member selection', async () => {
      // Arrange
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });

      // Act — add member 1
      act(() => {
        result.current.toggleMember(1);
      });

      // Assert — member 1 is selected
      expect(result.current.selectedMemberIds).toContain(1);

      // Act — toggle member 1 off
      act(() => {
        result.current.toggleMember(1);
      });

      // Assert — member 1 is no longer selected
      expect(result.current.selectedMemberIds).not.toContain(1);
    });

    it('should select all members', async () => {
      // Arrange
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });

      // Act
      act(() => {
        result.current.handleSelectAll();
      });

      // Assert
      expect(result.current.selectedMemberIds).toEqual([1, 2]);
    });

    it('should deselect all members', async () => {
      // Arrange
      const { result } = renderHook(() => useBlockerForm(makeParams()));

      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });

      // Act — select all first, then deselect
      act(() => {
        result.current.handleSelectAll();
      });
      expect(result.current.selectedMemberIds).toEqual([1, 2]);

      act(() => {
        result.current.handleDeselectAll();
      });

      // Assert
      expect(result.current.selectedMemberIds).toEqual([]);
    });
  });
});
