import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { useEventForm, type UseEventFormParams } from '@/hooks/useEventForm';
import { mockEvent } from '@/__tests__/fixtures/fixtures';
import { EVENT_TYPE_COLORS } from '@/lib/api';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

function makeParams(overrides: Partial<UseEventFormParams> = {}): UseEventFormParams {
  return {
    open: true,
    onOpenChange: vi.fn(),
    onSaved: vi.fn(),
    event: null,
    eventMemberIds: undefined,
    initialDate: undefined,
    prefill: null,
    ...overrides,
  };
}

describe('useEventForm', () => {
  beforeEach(() => {
    vi.clearAllMocks();
  });

  describe('create mode', () => {
    it('should initialize with default values when open=true', async () => {
      // Arrange & Act
      const { result } = renderHook(() => useEventForm(makeParams()));

      // Assert — wait for the useEffect to run
      await waitFor(() => {
        expect(result.current.eventType).toBe('Gig');
      });
      expect(result.current.title).toBe('');
      expect(result.current.startTime).toBe('19:00');
      expect(result.current.endTime).toBe('21:00');
      expect(result.current.isEdit).toBe(false);
    });

    it('should use initialDate when provided', async () => {
      // Arrange
      const initialDate = new Date(2026, 5, 20, 14, 30); // June 20, 14:30

      // Act
      const { result } = renderHook(() => useEventForm(makeParams({ initialDate })));

      // Assert
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      expect(result.current.startDate!.getFullYear()).toBe(2026);
      expect(result.current.startDate!.getMonth()).toBe(5);
      expect(result.current.startDate!.getDate()).toBe(20);
    });

    it('should validate empty title on save', async () => {
      // Arrange
      const { result } = renderHook(() => useEventForm(makeParams()));

      // Wait for form initialization
      await waitFor(() => {
        expect(result.current.eventType).toBe('Gig');
      });

      // Act — save without setting title
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert
      expect(result.current.titleError).toBe('Pflichtfeld');
    });

    it('should validate missing event type on save', async () => {
      // Arrange
      const { result } = renderHook(() => useEventForm(makeParams()));

      await waitFor(() => {
        expect(result.current.eventType).toBe('Gig');
      });

      // Act — clear event type then try to save
      act(() => {
        result.current.setEventType(null);
        result.current.setTitle('Test Event');
      });

      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — save should fail with error (title is set, but eventType is null)
      expect(result.current.saveError).toBeTruthy();
    });
  });

  describe('edit mode', () => {
    it('should populate form from event data', async () => {
      // Arrange
      const params = makeParams({
        event: mockEvent,
        eventMemberIds: [],
      });

      // Act
      const { result } = renderHook(() => useEventForm(params));

      // Assert
      await waitFor(() => {
        expect(result.current.title).toBe('Bandprobe');
      });
      expect(result.current.isEdit).toBe(true);
      expect(result.current.eventType).toBe('Probe');
      expect(result.current.location).toBe('Proberaum');
      expect(result.current.description).toBe('Setlist durchgehen');
    });

    it('should populate recipientIds from eventMemberIds', async () => {
      // Arrange
      const params = makeParams({
        event: mockEvent,
        eventMemberIds: [1, 2],
      });

      // Act
      const { result } = renderHook(() => useEventForm(params));

      // Assert
      await waitFor(() => {
        expect(result.current.recipientIds).toEqual([1, 2]);
      });
    });

    it('H-12: should refuse to save edits to a CANCELLED event', async () => {
      // Arrange — a cancelled event in edit mode (Save button is disabled in
      // the UI; this verifies the defense-in-depth guard behind it).
      const cancelledEvent = { ...mockEvent, status: 'CANCELLED' as const };
      const params = makeParams({ event: cancelledEvent, eventMemberIds: [] });

      // Act
      const { result } = renderHook(() => useEventForm(params));
      await waitFor(() => {
        expect(result.current.title).toBe('Bandprobe');
      });
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — the guard throws before any updateEvent call and surfaces
      // a German error; CANCELLED is final.
      expect(result.current.saveError).toContain('Abgesagte Termine');
    });
  });

  describe('prefill mode', () => {
    it('should populate form from prefill data', async () => {
      // Arrange
      const prefill = {
        title: 'iCloud Gig',
        startAt: '2026-04-10T20:00:00.000Z',
        endAt: '2026-04-10T23:00:00.000Z',
        location: 'Club XYZ',
        description: 'Support act',
        icloudEventId: 42,
      };

      // Act
      const { result } = renderHook(() => useEventForm(makeParams({ prefill })));

      // Assert
      await waitFor(() => {
        expect(result.current.title).toBe('iCloud Gig');
      });
      expect(result.current.location).toBe('Club XYZ');
      expect(result.current.description).toBe('Support act');
      expect(result.current.startTime).toBe('20:00');
      expect(result.current.endTime).toBe('23:00');
    });
  });

  describe('accentColor', () => {
    it('should return type color for known event type', async () => {
      // Arrange & Act
      const { result } = renderHook(() => useEventForm(makeParams()));

      // Assert — default eventType is 'Gig'
      await waitFor(() => {
        expect(result.current.eventType).toBe('Gig');
      });
      expect(result.current.accentColor).toBe(EVENT_TYPE_COLORS['Gig']);
    });
  });
});
