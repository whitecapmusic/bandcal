import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { useEventForm, type UseEventFormParams } from '@/hooks/useEventForm';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import { resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { api, EVENT_TYPE_COLORS, type EventSendStatus, type Member } from '@/lib/api';
import { showApiError } from '@/lib/errors';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// D-06c: control the authoritative getEventMembers reload path (eventMemberIds
// undefined -> useEventForm must fetch it itself) and observe whether
// updateEvent is ever reached.
const mockGetEventMembers = vi.fn();
const mockUpdateEvent = vi.fn();
const mockCreateEvent = vi.fn();
const mockCreateEventFromIcloud = vi.fn();
const mockGetEventSendStatus = vi.fn();
const mockCancelAndDeleteEvent = vi.fn();
const mockDeleteEvent = vi.fn();
const mockListMembers = vi.fn();

const mockToastWarning = vi.fn();
const mockToastSuccess = vi.fn();
vi.mock('sonner', () => ({
  toast: {
    warning: (...args: unknown[]) => mockToastWarning(...args) as unknown,
    success: (...args: unknown[]) => mockToastSuccess(...args) as unknown,
  },
}));

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getEventMembers: (...args: unknown[]) => mockGetEventMembers(...args) as Promise<unknown>,
      updateEvent: (...args: unknown[]) => mockUpdateEvent(...args) as Promise<unknown>,
      createEvent: (...args: unknown[]) => mockCreateEvent(...args) as Promise<unknown>,
      createEventFromIcloud: (...args: unknown[]) =>
        mockCreateEventFromIcloud(...args) as Promise<unknown>,
      getEventSendStatus: (...args: unknown[]) =>
        mockGetEventSendStatus(...args) as Promise<unknown>,
      cancelAndDeleteEvent: (...args: unknown[]) =>
        mockCancelAndDeleteEvent(...args) as Promise<unknown>,
      deleteEvent: (...args: unknown[]) => mockDeleteEvent(...args) as Promise<unknown>,
      listMembers: (...args: unknown[]) => mockListMembers(...args) as Promise<unknown>,
    },
  };
});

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

const SOURCE = {
  title: 'iCloud Gig',
  startAt: '2026-04-10T20:00:00.000Z',
  endAt: '2026-04-10T23:00:00.000Z',
  location: 'Club XYZ',
  description: null,
  allDay: 0,
};

const NEVER_INVITED: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  recipients: [],
  method: null,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
};

describe('useEventForm', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    resetPendingDeletesForTests();
    resetSyncActivityForTests();
    mockUpdateEvent.mockResolvedValue({ kind: 'saved', sequence: 1, skippedMemberIds: [] });
    mockCreateEvent.mockResolvedValue({ id: 99, skippedMemberIds: [] });
    mockCreateEventFromIcloud.mockResolvedValue({
      kind: 'created',
      id: 99,
      skippedMemberIds: [],
    });
    mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
    mockCancelAndDeleteEvent.mockResolvedValue({
      succeeded: 1,
      failed: 0,
      skipped: 0,
      errors: [],
    });
    mockDeleteEvent.mockResolvedValue(undefined);
    mockListMembers.mockResolvedValue([mockMember]);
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

    it('D-06c: eventMemberIds undefined -> authoritative getEventMembers reload succeeds, save proceeds', async () => {
      // Arrange — eventMemberIds is undefined (unknown, e.g. after a batch-load
      // failure elsewhere): useEventForm must reload it itself, authoritatively.
      mockGetEventMembers.mockResolvedValueOnce([3, 4]);
      const params = makeParams({ event: mockEvent, eventMemberIds: undefined });

      // Act
      const { result } = renderHook(() => useEventForm(params));

      // Assert — reloaded recipients land in state and getEventMembers was
      // called authoritatively for this event.
      await waitFor(() => {
        expect(result.current.recipientIds).toEqual([3, 4]);
      });
      expect(mockGetEventMembers).toHaveBeenCalledWith(mockEvent.id);
      // WR-02: loaded recipients are exposed as known.
      expect(result.current.recipientsLoaded).toBe(true);

      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — save proceeds normally once recipients are known.
      expect(mockUpdateEvent).toHaveBeenCalledTimes(1);
      expect(result.current.saveError).toBeNull();
    });

    it('D-06c: eventMemberIds undefined -> authoritative reload fails, save is blocked before updateEvent', async () => {
      // Arrange — both the batch load AND the single authoritative reload fail.
      mockGetEventMembers.mockRejectedValueOnce(new Error('network down'));
      const params = makeParams({ event: mockEvent, eventMemberIds: undefined });

      // Act
      const { result } = renderHook(() => useEventForm(params));

      await waitFor(() => {
        expect(mockGetEventMembers).toHaveBeenCalledWith(mockEvent.id);
      });
      // Let the rejected promise settle (recipientIds falls back to []).
      await waitFor(() => {
        expect(result.current.recipientIds).toEqual([]);
      });

      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — a German error blocks the save; updateEvent must never fire
      // with an unverified (possibly stale/empty) recipient list.
      expect(result.current.saveError).toContain('Teilnehmer');
      expect(mockUpdateEvent).not.toHaveBeenCalled();
      // WR-02: a failed load stays "unknown" (not "empty") for the CancelDialog.
      expect(result.current.recipientsLoaded).toBe(false);
    });

    it('keeps edits when eventMemberIds identity changes (EVT-03)', async () => {
      // Arrange — open edit form for event 1 with members [1,2]
      const { result, rerender } = renderHook((p: UseEventFormParams) => useEventForm(p), {
        initialProps: makeParams({ event: mockEvent, eventMemberIds: [1, 2] }),
      });
      await waitFor(() => {
        expect(result.current.title).toBe('Bandprobe');
      });

      // Act — user edits title and selection ...
      act(() => {
        result.current.setTitle('Neu');
        result.current.setRecipientIds([2]);
      });
      // ... then a background reload hands in a fresh array with the same content
      rerender(makeParams({ event: mockEvent, eventMemberIds: [1, 2] }));
      await act(async () => {
        await Promise.resolve();
      });

      // Assert — edits survive
      expect(result.current.title).toBe('Neu');
      expect(result.current.recipientIds).toEqual([2]);
    });

    it('reinitialises on different event id (EVT-03)', async () => {
      // Arrange
      const params = makeParams({ event: mockEvent, eventMemberIds: [1, 2] });
      const { result, rerender } = renderHook((p: UseEventFormParams) => useEventForm(p), {
        initialProps: params,
      });
      await waitFor(() => {
        expect(result.current.title).toBe('Bandprobe');
      });
      act(() => {
        result.current.setTitle('Neu');
      });

      // Act — a different event is opened
      const other = { ...mockEvent, id: 8, title: 'Anderer Termin' };
      rerender(makeParams({ event: other, eventMemberIds: [3] }));

      // Assert
      await waitFor(() => {
        expect(result.current.title).toBe('Anderer Termin');
      });
      expect(result.current.recipientIds).toEqual([3]);
    });

    it('still loads members when eventMemberIds is undefined (EVT-03)', async () => {
      // Arrange
      mockGetEventMembers.mockResolvedValue([5, 6]);

      // Act
      const { result } = renderHook(() =>
        useEventForm(makeParams({ event: mockEvent, eventMemberIds: undefined })),
      );

      // Assert — loaded exactly once for this event
      await waitFor(() => {
        expect(result.current.recipientIds).toEqual([5, 6]);
      });
      expect(mockGetEventMembers).toHaveBeenCalledTimes(1);
      expect(mockGetEventMembers).toHaveBeenCalledWith(mockEvent.id);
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
        allDay: false,
        icloudEventId: 42,
        source: SOURCE,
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

    // [D-13-Parität] Einzel-Forward akzeptiert Termine ohne Dauer (Backend
    // validate_event_input: end >= start); abgelehnt wird nur end < start.
    describe('Null-Dauer (D-13)', () => {
      const zeroDuration = {
        title: 'iCloud Gig',
        startAt: '2026-04-10T20:00:00.000Z',
        endAt: '2026-04-10T20:00:00.000Z',
        location: 'Club XYZ',
        description: 'Support act',
        allDay: false,
        icloudEventId: 42,
        source: SOURCE,
      };

      it('forward with start == end creates the event from the iCloud source', async () => {
        const { result } = renderHook(() => useEventForm(makeParams({ prefill: zeroDuration })));
        await waitFor(() => {
          expect(result.current.title).toBe('iCloud Gig');
        });
        expect(result.current.startTime).toBe(result.current.endTime);
        act(() => {
          result.current.setEventType('Gig');
        });

        await act(async () => {
          await result.current.handleSave();
        });

        expect(result.current.saveError).toBeNull();
        expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
        const [, , startAt, endAt] = mockCreateEventFromIcloud.mock.calls[0] as [
          number,
          string,
          string,
          string,
        ];
        expect(endAt).toBe(startAt);
      });

      it('forward with end before start is still rejected', async () => {
        const { result } = renderHook(() => useEventForm(makeParams({ prefill: zeroDuration })));
        await waitFor(() => {
          expect(result.current.title).toBe('iCloud Gig');
        });
        act(() => {
          result.current.setEventType('Gig');
          result.current.setStartTime('21:00');
          result.current.setEndTime('20:00');
        });

        await act(async () => {
          await result.current.handleSave();
        });

        expect(result.current.saveError).toBe('Ende darf nicht vor dem Beginn liegen');
        expect(mockCreateEvent).not.toHaveBeenCalled();
        expect(mockCreateEventFromIcloud).not.toHaveBeenCalled();
      });

      it('own event (no prefill) with start == end stays rejected', async () => {
        const { result } = renderHook(() => useEventForm(makeParams()));
        await waitFor(() => {
          expect(result.current.eventType).toBe('Gig');
        });
        act(() => {
          result.current.setTitle('Probe');
          result.current.setAllDay(false);
          result.current.setStartTime('20:00');
          result.current.setEndTime('20:00');
        });

        await act(async () => {
          await result.current.handleSave();
        });

        expect(result.current.saveError).toBe('Enddatum muss nach dem Startdatum liegen');
        expect(mockCreateEvent).not.toHaveBeenCalled();
      });
    });
  });

  describe('Weiterleiten (D-23)', () => {
    const prefill = {
      title: 'iCloud Gig',
      startAt: '2026-04-10T20:00:00.000Z',
      endAt: '2026-04-10T23:00:00.000Z',
      location: 'Club XYZ',
      description: 'Support act',
      allDay: false,
      icloudEventId: 42,
      source: SOURCE,
    };

    async function saveForward(params: UseEventFormParams) {
      const rendered = renderHook(() => useEventForm(params));
      await waitFor(() => {
        expect(rendered.result.current.title).toBe('iCloud Gig');
      });
      act(() => {
        rendered.result.current.setEventType('Probe');
        rendered.result.current.setManagerNotes('Gage offen');
        rendered.result.current.setRecipientIds([3, 4]);
      });
      await act(async () => {
        await rendered.result.current.handleSave();
      });
      return rendered;
    }

    // D-38: Der Hinweis des vorigen Speicherns darf beim Weiterleiten nicht kleben.
    it('neuer Termin mit gelöschtem Teilnehmer: Hinweis, beim nächsten Formular nicht mehr', async () => {
      mockCreateEvent.mockResolvedValue({ id: 99, skippedMemberIds: [2] });
      const initialDate = new Date(2026, 5, 20);
      const { result, rerender } = renderHook(
        (params: UseEventFormParams) => useEventForm(params),
        { initialProps: makeParams({ initialDate }) },
      );
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      act(() => {
        result.current.setTitle('Eigener Gig');
        result.current.setRecipientIds([1, 2]);
      });

      await act(async () => {
        await result.current.handleSave();
      });

      expect(mockToastWarning.mock.calls).toEqual([
        [
          'Termin gespeichert',
          {
            description: '1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.',
            duration: Infinity,
          },
        ],
      ]);
      expect(mockToastSuccess).not.toHaveBeenCalled();

      rerender(makeParams({ open: false }));
      rerender(makeParams({ prefill }));
      await waitFor(() => {
        expect(result.current.title).toBe('iCloud Gig');
      });
      act(() => {
        result.current.setEventType('Probe');
      });
      await act(async () => {
        await result.current.handleSave();
      });

      expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
      expect(mockToastSuccess.mock.calls).toEqual([['Termin gespeichert']]);
      expect(mockToastWarning).toHaveBeenCalledTimes(1);
    });

    it('mit iCloud-Vorbelegung legt genau ein Command den Termin an', async () => {
      const params = makeParams({ prefill });

      const { result } = await saveForward(params);

      expect(result.current.saveError).toBeNull();
      expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
      expect(mockCreateEventFromIcloud).toHaveBeenCalledWith(
        42,
        'iCloud Gig',
        '2026-04-10T20:00:00.000Z',
        '2026-04-10T23:00:00.000Z',
        'Club XYZ',
        'Support act',
        'Gage offen',
        false,
        'Probe',
        [3, 4],
        SOURCE,
      );
      expect(mockCreateEvent).not.toHaveBeenCalled();
      expect(params.onSaved).toHaveBeenCalledTimes(1);
    });

    it('nennt beim Weiterleiten übersprungene Teilnehmer', async () => {
      mockCreateEventFromIcloud.mockResolvedValue({
        kind: 'created',
        id: 99,
        skippedMemberIds: [4],
      });
      const params = makeParams({ prefill });

      await saveForward(params);

      expect(mockToastWarning.mock.calls).toEqual([
        [
          'Termin gespeichert',
          {
            description: '1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.',
            duration: Infinity,
          },
        ],
      ]);
      expect(params.onSaved).toHaveBeenCalledTimes(1);
    });

    // D-26: Hat sich die Quelle geändert, entscheidet der Nutzer.
    describe('geänderte Quelle', () => {
      const CURRENT = {
        title: 'iCloud Gig verlegt',
        startAt: '2026-04-11T18:00:00.000Z',
        endAt: '2026-04-11T19:30:00.000Z',
        location: 'Stadthalle',
        description: null,
        allDay: 0,
      };
      const NEWER = { ...CURRENT, title: 'iCloud Gig abermals' };
      const changed = (current: typeof SOURCE | typeof CURRENT = CURRENT) => ({
        kind: 'sourceChanged',
        current,
      });
      const callArgs = () => mockCreateEventFromIcloud.mock.calls as unknown[][];

      async function saveIntoChange(params = makeParams({ prefill })) {
        mockCreateEventFromIcloud.mockResolvedValueOnce(changed());
        const rendered = await saveForward(params);
        return { ...rendered, params };
      }

      it('wird zur Rückfrage, ohne Fehlertext und Erfolg', async () => {
        const { result, params } = await saveIntoChange();

        expect(result.current.sourceConflict).toEqual({ seen: SOURCE, current: CURRENT });
        expect(result.current.saveError).toBeNull();
        expect(params.onSaved).not.toHaveBeenCalled();
        expect(params.onOpenChange).not.toHaveBeenCalled();
        expect(mockToastSuccess).not.toHaveBeenCalled();
        expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
      });

      it('„Neuen Stand laden“ übernimmt die Quellfelder und lässt die eigenen Angaben', async () => {
        const { result, params } = await saveIntoChange();

        act(() => {
          result.current.handleLoadSource();
        });

        expect(result.current.sourceConflict).toBeNull();
        expect(result.current.title).toBe('iCloud Gig verlegt');
        expect(result.current.startDate).toEqual(new Date(2026, 3, 11, 18, 0));
        expect(result.current.startTime).toBe('18:00');
        expect(result.current.endTime).toBe('19:30');
        expect(result.current.allDay).toBe(false);
        expect(result.current.location).toBe('Stadthalle');
        expect(result.current.description).toBe('');
        expect(result.current.eventType).toBe('Probe');
        expect(result.current.recipientIds).toEqual([3, 4]);
        expect(result.current.managerNotes).toBe('Gage offen');
        expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
        expect(params.onOpenChange).not.toHaveBeenCalled();

        await act(async () => {
          await result.current.handleSave();
        });

        expect(callArgs()[1]).toEqual([
          42,
          'iCloud Gig verlegt',
          '2026-04-11T18:00:00.000Z',
          '2026-04-11T19:30:00.000Z',
          'Stadthalle',
          null,
          'Gage offen',
          false,
          'Probe',
          [3, 4],
          CURRENT,
        ]);
      });

      it('ein ganztägiger neuer Stand wird ganztägig geladen', async () => {
        const allDay = {
          ...CURRENT,
          startAt: '2026-04-11T00:00:00.000Z',
          endAt: '2026-04-12T23:59:59.000Z',
          allDay: 1,
        };
        mockCreateEventFromIcloud.mockResolvedValueOnce(changed(allDay));
        const { result } = await saveForward(makeParams({ prefill }));

        act(() => {
          result.current.handleLoadSource();
        });
        await act(async () => {
          await result.current.handleSave();
        });

        expect(result.current.allDay).toBe(true);
        expect(callArgs()[1].slice(2, 4)).toEqual([allDay.startAt, allDay.endAt]);
        expect(callArgs()[1][7]).toBe(true);
      });

      // Verwerfen-Schutz: der geladene Stand gilt als Ausgang, Eigenes bleibt ungespeichert.
      it('nach dem Laden zählen nur die eigenen Angaben als ungespeichert', async () => {
        mockListMembers.mockResolvedValue([{ id: 3, active: 1 }]);
        mockCreateEventFromIcloud.mockResolvedValueOnce(changed());
        const params = makeParams({ prefill });
        const { result } = renderHook(() => useEventForm(params));
        await waitFor(() => {
          expect(result.current.recipientIds).toEqual([3]);
        });
        act(() => {
          result.current.setEventType('Probe');
        });
        await act(async () => {
          await result.current.handleSave();
        });

        act(() => {
          result.current.handleLoadSource();
        });
        expect(result.current.isDirty).toBe(true);

        act(() => {
          result.current.setEventType(null);
        });
        expect(result.current.isDirty).toBe(false);
      });

      it('„Meinen behalten“ legt mit denselben Werten gegen den neuen Stand an', async () => {
        const { result, params } = await saveIntoChange();

        await act(async () => {
          await result.current.handleKeepOverSource();
        });

        expect(callArgs()).toHaveLength(2);
        expect(callArgs()[1]).toEqual([...callArgs()[0].slice(0, -1), CURRENT]);
        expect(result.current.sourceConflict).toBeNull();
        expect(mockToastSuccess.mock.calls).toEqual([['Termin gespeichert']]);
        expect(params.onOpenChange).toHaveBeenCalledWith(false);
      });

      it('ändert sich die Quelle noch einmal, fragt es wieder', async () => {
        const { result, params } = await saveIntoChange();
        mockCreateEventFromIcloud.mockResolvedValueOnce(changed(NEWER));

        await act(async () => {
          await result.current.handleKeepOverSource();
        });

        expect(result.current.sourceConflict).toEqual({ seen: CURRENT, current: NEWER });
        expect(params.onOpenChange).not.toHaveBeenCalled();
        expect(mockToastSuccess).not.toHaveBeenCalled();
      });

      it('„Zurück“ lässt den alten Vergleichsstand stehen', async () => {
        const { result } = await saveIntoChange();

        act(() => {
          result.current.dismissSourceConflict();
        });
        expect(result.current.sourceConflict).toBeNull();
        expect(result.current.title).toBe('iCloud Gig');

        await act(async () => {
          await result.current.handleSave();
        });

        expect(callArgs()[1].slice(-1)).toEqual([SOURCE]);
      });

      it('die Rückfrage überlebt weder Schließen noch ein neues Formular', async () => {
        mockCreateEventFromIcloud.mockResolvedValueOnce(changed());
        const first = makeParams({ prefill });
        const { result, rerender } = renderHook((p: UseEventFormParams) => useEventForm(p), {
          initialProps: first,
        });
        await waitFor(() => {
          expect(result.current.title).toBe('iCloud Gig');
        });
        act(() => {
          result.current.setEventType('Probe');
          result.current.setRecipientIds([1]);
        });
        await act(async () => {
          await result.current.handleSave();
        });
        expect(result.current.sourceConflict).not.toBeNull();

        rerender({ ...first, open: false });
        expect(result.current.sourceConflict).toBeNull();

        rerender(first);
        await waitFor(() => {
          expect(result.current.title).toBe('iCloud Gig');
        });
        expect(result.current.sourceConflict).toBeNull();
      });
    });

    it('verschwundene Quelle: Fehler, Fenster offen, die Liste lädt neu', async () => {
      mockCreateEventFromIcloud.mockResolvedValue({ kind: 'sourceGone' });
      const params = makeParams({ prefill });

      const { result } = await saveForward(params);

      expect(result.current.saveError).toBe(
        'Den iCloud-Termin gibt es nicht mehr. Es wurde nichts angelegt.',
      );
      expect(params.onSaved).toHaveBeenCalledTimes(1);
      expect(params.onOpenChange).not.toHaveBeenCalled();
      expect(mockToastSuccess).not.toHaveBeenCalled();
    });

    // Die Antwort kommt erst, wenn schon ein anderes Formular offen ist.
    it('späte Abweichung landet nicht im nächsten Formular', async () => {
      let answer!: (value: unknown) => void;
      mockCreateEventFromIcloud.mockReturnValue(new Promise((resolve) => (answer = resolve)));
      const params = makeParams({ prefill });
      const { result, rerender } = renderHook((p: UseEventFormParams) => useEventForm(p), {
        initialProps: params,
      });
      await waitFor(() => {
        expect(result.current.title).toBe('iCloud Gig');
      });
      act(() => {
        result.current.setEventType('Probe');
        result.current.setRecipientIds([1]);
      });
      let saving!: Promise<void>;
      act(() => {
        saving = result.current.handleSave();
      });

      rerender(makeParams({ open: false }));
      rerender(makeParams({ initialDate: new Date(2026, 5, 20) }));
      await act(async () => {
        answer({ kind: 'sourceChanged', current: SOURCE });
        await saving;
      });

      expect(result.current.saveError).toBeNull();
      expect(result.current.sourceConflict).toBeNull();
      expect(mockToastWarning.mock.calls).toEqual([
        ['Nicht gespeichert: Der iCloud-Termin wurde inzwischen geändert oder gelöscht.'],
      ]);
      expect(mockToastSuccess).not.toHaveBeenCalled();
    });

    it('ohne Vorbelegung bleibt es bei createEvent', async () => {
      const initialDate = new Date(2026, 5, 20, 14, 30);
      const params = makeParams({ initialDate });
      const { result } = renderHook(() => useEventForm(params));
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      act(() => {
        result.current.setTitle('Eigener Gig');
        result.current.setRecipientIds([1]);
      });

      await act(async () => {
        await result.current.handleSave();
      });

      expect(mockCreateEvent).toHaveBeenCalledTimes(1);
      expect(mockCreateEvent).toHaveBeenCalledWith(
        'Eigener Gig',
        '2026-06-20T00:00:00.000Z',
        '2026-06-20T23:59:59.000Z',
        null,
        null,
        null,
        true,
        'Gig',
        'TENTATIVE',
        [1],
      );
      expect(mockCreateEventFromIcloud).not.toHaveBeenCalled();
    });

    it('Ablehnung legt keinen Termin an', async () => {
      // AppError kommt ueber die IPC-Bruecke als reiner String an.
      const reason = 'Dieser iCloud-Termin wurde bereits in BandCal übernommen';
      mockCreateEventFromIcloud.mockRejectedValue(reason);
      const params = makeParams({ prefill });

      const { result } = await saveForward(params);

      expect(result.current.saveError).toBe(reason);
      expect(params.onSaved).not.toHaveBeenCalled();
      expect(params.onOpenChange).not.toHaveBeenCalled();
      expect(mockCreateEvent).not.toHaveBeenCalled();
    });
  });

  describe('Vergleichsstand (D-11, D-12)', () => {
    const THREE: Member[] = [1, 2, 3].map((id) => ({ ...mockMember, id }));
    const prefill = {
      title: 'iCloud Gig',
      startAt: '2026-04-10T20:00:00.000Z',
      endAt: '2026-04-10T23:00:00.000Z',
      location: 'Club XYZ',
      description: 'Support act',
      allDay: false,
      icloudEventId: 42,
      source: SOURCE,
    };
    const PENDING_TEXT = 'Teilnehmer werden noch geladen, bitte gleich noch einmal speichern';

    function deferred<T>() {
      let resolve!: (value: T) => void;
      let reject!: (reason: unknown) => void;
      const promise = new Promise<T>((res, rej) => {
        resolve = res;
        reject = rej;
      });
      return { promise, resolve, reject };
    }

    async function open(params: UseEventFormParams) {
      const rendered = renderHook((p: UseEventFormParams) => useEventForm(p), {
        initialProps: params,
      });
      await act(async () => {
        await Promise.resolve();
      });
      return rendered;
    }

    const modes = {
      neu: () => makeParams(),
      'aus iCloud': () => makeParams({ prefill }),
      bearbeiten: () => makeParams({ event: mockEvent, eventMemberIds: [1] }),
    };

    for (const [name, params] of Object.entries(modes)) {
      it(`nach dem Laden nicht geändert: ${name}`, async () => {
        const { result } = await open(params());

        expect(result.current.isDirty).toBe(false);
      });
    }

    it('bleibt unverändert, wenn die Mitglieder später eintreffen', async () => {
      const members = deferred<Member[]>();
      mockListMembers.mockReturnValue(members.promise);
      const { result } = await open(makeParams());
      expect(result.current.isDirty).toBe(false);

      await act(async () => {
        members.resolve(THREE);
        await members.promise;
      });

      expect(result.current.recipientIds).toEqual([1, 2, 3]);
      expect(result.current.isDirty).toBe(false);
    });

    it('bleibt unverändert, wenn die Teilnehmer später eintreffen', async () => {
      const members = deferred<number[]>();
      mockGetEventMembers.mockReturnValue(members.promise);
      const { result } = await open(makeParams({ event: mockEvent }));
      expect(result.current.isDirty).toBe(false);

      await act(async () => {
        members.resolve([2, 1]);
        await members.promise;
      });

      expect(result.current.recipientIds).toEqual([2, 1]);
      expect(result.current.isDirty).toBe(false);
    });

    for (const [name, p] of [
      ['neu', undefined],
      ['aus iCloud', prefill],
    ] as const) {
      for (const outcome of ['Erfolg', 'Fehler'] as const) {
        it(`${name}: legt vor den Mitgliedern nichts an, nach ${outcome} schon`, async () => {
          const members = deferred<Member[]>();
          mockListMembers.mockReturnValue(members.promise);
          const { result } = await open(makeParams({ prefill: p }));
          act(() => {
            result.current.setEventType('Gig');
            result.current.setTitle('Konzert');
          });

          await act(async () => {
            await result.current.handleSave();
          });

          expect(result.current.saveError).toBe(PENDING_TEXT);
          expect(mockCreateEvent).not.toHaveBeenCalled();
          expect(mockCreateEventFromIcloud).not.toHaveBeenCalled();

          await act(async () => {
            if (outcome === 'Erfolg') members.resolve(THREE);
            else members.reject('kaputt');
            await members.promise.catch(() => undefined);
          });
          await act(async () => {
            await result.current.handleSave();
          });

          const create = p ? mockCreateEventFromIcloud : mockCreateEvent;
          expect(create).toHaveBeenCalledTimes(1);
          // `recipientIds` ist bei beiden Commands das zehnte Argument.
          expect(create.mock.calls[0]?.[9]).toEqual(outcome === 'Erfolg' ? [1, 2, 3] : []);
        });
      }
    }

    type Form = ReturnType<typeof useEventForm>;
    const fields: [string, (f: Form) => void, (f: Form) => void][] = [
      ['Typ', (f) => f.setEventType('Gig'), (f) => f.setEventType('Probe')],
      ['Titel', (f) => f.setTitle('Bandprobe '), (f) => f.setTitle('Bandprobe')],
      [
        'Startdatum',
        (f) => f.setStartDate(new Date(2026, 2, 16)),
        (f) => f.setStartDate(new Date(2026, 2, 15)),
      ],
      ['Startzeit', (f) => f.setStartTime('18:00'), (f) => f.setStartTime('19:00')],
      [
        'Enddatum',
        (f) => f.setEndDate(new Date(2026, 2, 16)),
        (f) => f.setEndDate(new Date(2026, 2, 15)),
      ],
      ['Endzeit', (f) => f.setEndTime('22:00'), (f) => f.setEndTime('21:00')],
      ['Ort', (f) => f.setLocation('Halle'), (f) => f.setLocation('Proberaum')],
      [
        'Beschreibung',
        (f) => f.setDescription('neu'),
        (f) => f.setDescription('Setlist durchgehen'),
      ],
      ['Manager-Notizen', (f) => f.setManagerNotes('Gage'), (f) => f.setManagerNotes('')],
      ['Ganztägig', (f) => f.setAllDay(true), (f) => f.setAllDay(false)],
      ['Teilnehmer', (f) => f.setRecipientIds([1, 3]), (f) => f.setRecipientIds([1, 3, 2])],
    ];

    for (const [name, change, revert] of fields) {
      it(`${name}: ändern macht geändert, zurückändern nicht`, async () => {
        const { result } = await open(makeParams({ event: mockEvent, eventMemberIds: [1, 2, 3] }));

        act(() => change(result.current));
        expect(result.current.isDirty).toBe(true);

        act(() => revert(result.current));
        expect(result.current.isDirty).toBe(false);
      });
    }

    it('Teilnehmer nicht ladbar, Titel geändert: geändert', async () => {
      mockGetEventMembers.mockRejectedValue(new Error('offline'));
      const { result } = await open(makeParams({ event: mockEvent }));
      expect(result.current.isDirty).toBe(false);

      act(() => result.current.setTitle('Anders'));

      expect(result.current.isDirty).toBe(true);
    });

    it('Mitglieder nicht ladbar: eine Auswahl von Hand zählt als Änderung', async () => {
      mockListMembers.mockRejectedValue(new Error('offline'));
      const { result } = await open(makeParams());
      expect(result.current.isDirty).toBe(false);

      act(() => result.current.setRecipientIds([1]));

      expect(result.current.isDirty).toBe(true);
    });

    for (const [name, p] of [
      ['neu', undefined],
      ['aus iCloud', prefill],
    ] as const) {
      it(`${name}: während des Ladens getippt ist geändert und bleibt stehen`, async () => {
        const members = deferred<Member[]>();
        mockListMembers.mockReturnValue(members.promise);
        const { result } = await open(makeParams({ prefill: p }));

        act(() => result.current.setTitle('Getippt'));
        expect(result.current.isDirty).toBe(true);

        await act(async () => {
          members.resolve(THREE);
          await members.promise;
        });

        expect(result.current.title).toBe('Getippt');
        expect(result.current.isDirty).toBe(true);
      });
    }

    it('bearbeiten: während des Ladens getippt ist geändert und bleibt stehen', async () => {
      const members = deferred<number[]>();
      mockGetEventMembers.mockReturnValue(members.promise);
      const { result } = await open(makeParams({ event: mockEvent }));

      act(() => result.current.setTitle('Getippt'));
      expect(result.current.isDirty).toBe(true);

      await act(async () => {
        members.resolve([1]);
        await members.promise;
      });

      expect(result.current.title).toBe('Getippt');
      expect(result.current.isDirty).toBe(true);
    });

    it('während des Ladens gewählte Teilnehmer werden nicht überschrieben', async () => {
      const members = deferred<Member[]>();
      mockListMembers.mockReturnValue(members.promise);
      const { result } = await open(makeParams());

      act(() => result.current.setRecipientIds([2]));
      await act(async () => {
        members.resolve(THREE);
        await members.promise;
      });

      expect(result.current.recipientIds).toEqual([2]);
      expect(result.current.isDirty).toBe(true);
    });

    it('späte Teilnehmer des vorigen Termins löschen die iCloud-Verknüpfung nicht', async () => {
      const members = deferred<number[]>();
      mockGetEventMembers.mockReturnValue(members.promise);
      const { result, rerender } = await open(makeParams({ event: mockEvent }));
      rerender(makeParams({ open: false }));
      rerender(makeParams({ prefill }));
      await waitFor(() => {
        expect(result.current.title).toBe('iCloud Gig');
      });

      await act(async () => {
        members.resolve([1]);
        await members.promise;
      });
      act(() => result.current.setEventType('Gig'));
      await act(async () => {
        await result.current.handleSave();
      });

      expect(mockCreateEventFromIcloud).toHaveBeenCalledTimes(1);
      expect(mockCreateEvent).not.toHaveBeenCalled();
    });

    it('markPristine übernimmt den aktuellen oder den übergebenen Stand', async () => {
      const { result } = await open(makeParams({ event: mockEvent, eventMemberIds: [1] }));
      act(() => result.current.setTitle('Eins'));
      const snapshot = result.current.currentSnapshot();

      act(() => result.current.markPristine());
      expect(result.current.isDirty).toBe(false);

      act(() => result.current.setTitle('Zwei'));
      act(() => result.current.markPristine(snapshot));
      expect(result.current.isDirty).toBe(true);
      act(() => result.current.setTitle('Eins'));
      expect(result.current.isDirty).toBe(false);
    });
  });

  describe('Termin ohne Dauer bearbeiten (D-15, D-37)', () => {
    const stored = { ...mockEvent, end_at: mockEvent.start_at };

    async function edit(event: typeof mockEvent) {
      const rendered = renderHook(() => useEventForm(makeParams({ event, eventMemberIds: [1] })));
      await waitFor(() => {
        expect(rendered.result.current.title).toBe('Bandprobe');
      });
      return rendered;
    }

    async function save(result: { current: ReturnType<typeof useEventForm> }) {
      await act(async () => {
        await result.current.handleSave();
      });
    }

    it('unverändert speichern geht', async () => {
      const { result } = await edit(stored);

      await save(result);

      expect(result.current.saveError).toBeNull();
      expect(mockUpdateEvent).toHaveBeenCalledTimes(1);
    });

    it('um einen Tag verschoben speichern geht', async () => {
      const { result } = await edit(stored);
      act(() => {
        result.current.setStartDate(new Date(2026, 2, 16));
        result.current.setEndDate(new Date(2026, 2, 16));
      });

      await save(result);

      expect(result.current.saveError).toBeNull();
      const [, , startAt, endAt] = mockUpdateEvent.mock.calls[0] as [
        number,
        string,
        string,
        string,
      ];
      expect(startAt).toBe('2026-03-16T19:00:00.000Z');
      expect(endAt).toBe(startAt);
    });

    it('Ende vor Beginn wird abgelehnt', async () => {
      const { result } = await edit(stored);
      act(() => result.current.setEndTime('18:00'));

      await save(result);

      expect(result.current.saveError).toBe('Ende darf nicht vor dem Beginn liegen');
      expect(mockUpdateEvent).not.toHaveBeenCalled();
    });

    it('Termin mit Dauer auf Ende gleich Beginn wird abgelehnt', async () => {
      const { result } = await edit(mockEvent);
      act(() => result.current.setEndTime('19:00'));

      await save(result);

      expect(result.current.saveError).toBe('Enddatum muss nach dem Startdatum liegen');
      expect(mockUpdateEvent).not.toHaveBeenCalled();
    });
  });

  describe('Erfolgsmeldung (D-18)', () => {
    async function saveEdit() {
      const rendered = renderHook(() =>
        useEventForm(makeParams({ event: mockEvent, eventMemberIds: [1] })),
      );
      await waitFor(() => {
        expect(rendered.result.current.title).toBe('Bandprobe');
      });
      await act(async () => {
        await rendered.result.current.handleSave();
      });
    }

    it('erfolgreiches Speichern meldet einmal „Termin gespeichert“', async () => {
      await saveEdit();

      expect(mockToastSuccess).toHaveBeenCalledTimes(1);
      expect(mockToastSuccess).toHaveBeenCalledWith('Termin gespeichert');
    });

    it('ein Fehler meldet keinen Erfolg', async () => {
      mockUpdateEvent.mockRejectedValue('kaputt');

      await saveEdit();

      expect(mockUpdateEvent).toHaveBeenCalledTimes(1);
      expect(mockToastSuccess).not.toHaveBeenCalled();
    });
  });

  describe('enabledTypes', () => {
    it('IN-05: laedt enabledTypes aus dem Settings-Effekt gemaess mockSettings.enabled_event_types', async () => {
      // Arrange & Act
      const { result } = renderHook(() => useEventForm(makeParams()));

      // Assert — the global IPC mock (vitest.setup.ts) now serves
      // mockSettings from a single source, so the settings effect's
      // s.enabled_event_types.split(',') actually runs and lands in state.
      await waitFor(() => {
        expect(result.current.enabledTypes).toEqual(mockSettings.enabled_event_types.split(','));
      });
    });
  });

  describe('delete routing', () => {
    async function deleteWith(
      status: EventSendStatus,
      overrides: Partial<UseEventFormParams> = {},
    ) {
      mockGetEventSendStatus.mockResolvedValue(status);
      mockGetEventMembers.mockResolvedValue([]);
      const params = makeParams({ event: mockEvent, ...overrides });
      const rendered = renderHook(() => useEventForm(params));
      await waitFor(() => {
        expect(rendered.result.current.sendStatus).toEqual(status);
      });
      return rendered;
    }

    // D-22: last_sent_at kennt nur aktuelle Mitglieder. Ist das Mitglied mit der nur
    // möglicherweise angekommenen Einladung ausgetragen, bleibt has_sent_request.
    it('SEC-13: eingeladen ohne aktuellen Empfänger -> Absagen und löschen', async () => {
      const { result } = await deleteWith({ ...NEVER_INVITED, has_sent_request: true });
      expect(result.current.deleteIsCancelAndDelete).toBe(true);

      await act(async () => {
        await result.current.handleDelete();
      });

      expect(mockCancelAndDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockDeleteEvent).not.toHaveBeenCalled();
    });

    // D-23: Absagen und löschen meldet gescheiterte Absagen.
    it('SEC-13: gescheiterte Absagen beim Löschen werden mit Grund gemeldet', async () => {
      mockCancelAndDeleteEvent.mockResolvedValue({
        succeeded: 1,
        failed: 1,
        skipped: 0,
        errors: ['Bert: möglicherweise schon angekommen'],
      });
      const { result } = await deleteWith({ ...NEVER_INVITED, has_sent_request: true });

      await act(async () => {
        await result.current.handleDelete();
      });

      expect(mockToastWarning).toHaveBeenCalledWith(
        'Termin abgesagt, aber 1 Absage fehlgeschlagen',
        {
          description:
            'Bert: möglicherweise schon angekommen\nAm abgesagten Termin lässt sich die Absage über „Absage senden“ wiederholen.',
          duration: Infinity,
        },
      );
    });

    it('ohne Fehler bleibt Absagen und löschen ohne Meldung', async () => {
      const { result } = await deleteWith({ ...NEVER_INVITED, has_sent_request: true });

      await act(async () => {
        await result.current.handleDelete();
      });

      expect(mockToastWarning).not.toHaveBeenCalled();
    });

    it('nie eingeladen -> hartes Löschen', async () => {
      const onSaved = vi.fn();
      const { result } = await deleteWith(NEVER_INVITED, { onSaved });
      expect(result.current.deleteIsCancelAndDelete).toBe(false);

      await act(async () => {
        await result.current.handleDelete();
      });

      expect(mockDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
      // Sofort-Weg (Backend ohne zurückgekehrten Sync): Erfolgsmeldung und onSaved.
      expect(mockToastSuccess).toHaveBeenCalledWith('Termin gelöscht');
      expect(onSaved).toHaveBeenCalledTimes(1);
    });

    // D-19: Ein komplett abgelehnter Versand setzt last_sent_at, hat aber niemanden erreicht.
    it('D-19: nur gescheiterte Einladungen (last_sent_at) -> hartes Löschen', async () => {
      const { result } = await deleteWith({
        ...NEVER_INVITED,
        last_sent_at: '2026-01-01T10:00:00.000Z',
        method: 'REQUEST',
        recipients: [
          {
            member_id: 1,
            member_name: 'Anna',
            status: 'failed',
            sent_at: '2026-01-01T10:00:00.000Z',
            error: '550 abgelehnt',
          },
        ],
      });
      expect(result.current.deleteIsCancelAndDelete).toBe(false);

      await act(async () => {
        await result.current.handleDelete();
      });

      expect(mockDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
    });
  });

  describe('Löschen abgesagter Termine (D-21, D-22)', () => {
    const NACHWEIS =
      'Abgesagte Termine bleiben als Nachweis erhalten und können nicht gelöscht werden';
    const REJECTED =
      "Termin wurde bereits versendet. Bitte 'Termin absagen und löschen' nutzen, damit die Teilnehmer eine Absage-E-Mail erhalten.";
    const REACHED: EventSendStatus = { ...NEVER_INVITED, has_sent_request: true };

    async function openForm(
      status: EventSendStatus = NEVER_INVITED,
      eventStatus: 'CANCELLED' | 'CONFIRMED' = 'CANCELLED',
    ) {
      mockGetEventSendStatus.mockResolvedValue(status);
      const params = makeParams({
        event: { ...mockEvent, status: eventStatus },
        eventMemberIds: [1],
      });
      const view = renderHook(() => useEventForm(params));
      await waitFor(() => expect(view.result.current.sendStatus).toEqual(status));
      return { ...view, params };
    }

    it('nie erreicht -> hartes Löschen statt Absage', async () => {
      const { result, params } = await openForm();
      expect(result.current.deleteIsCancelAndDelete).toBe(false);
      expect(result.current.cancelledDeleteBlock).toBeNull();

      await act(() => result.current.handleDelete());

      expect(mockDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
      expect(mockToastSuccess).toHaveBeenCalledWith('Termin gelöscht');
      expect(params.onOpenChange).toHaveBeenCalledWith(false);
    });

    it('Statusabfrage scheitert beim Löschen -> sofort deleteEvent, nie Absage', async () => {
      // Backend frei: Der Weg mit „Rückgängig“ wäre möglich und finge mit getDbPath an.
      resetSyncActivityForTests({ idle: true });
      const getDbPath = vi.spyOn(api, 'getDbPath');
      const { result, params } = await openForm();
      mockGetEventSendStatus.mockRejectedValue('Datenbank gesperrt');

      await act(() => result.current.handleDelete());

      expect(mockDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
      expect(getDbPath).not.toHaveBeenCalled();
      expect(params.onOpenChange).toHaveBeenCalledWith(false);
      getDbPath.mockRestore();
    });

    it.each([
      ['Statusabfrage gescheitert', true],
      ['Rückgängig nicht möglich', false],
    ])('Backend lehnt ab (%s) -> Nachweis-Text, Fenster bleibt', async (_name, queryFails) => {
      const { result, params } = await openForm();
      if (queryFails) mockGetEventSendStatus.mockRejectedValue('Datenbank gesperrt');
      mockDeleteEvent.mockRejectedValue(REJECTED);
      act(() => result.current.setDeleteConfirmOpen(true));

      await act(() => result.current.handleDelete());

      expect(result.current.saveError).toBe(NACHWEIS);
      expect(vi.mocked(showApiError)).toHaveBeenCalledWith(NACHWEIS, expect.any(String));
      expect(result.current.deleteConfirmOpen).toBe(false);
      expect(result.current.isDeleting).toBe(false);
      expect(params.onOpenChange).not.toHaveBeenCalled();
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
    });

    it('andere Ablehnung bleibt unverändert', async () => {
      const { result } = await openForm();
      mockGetEventSendStatus.mockRejectedValue('Datenbank gesperrt');
      mockDeleteEvent.mockRejectedValue('Database error: disk I/O error');

      await act(() => result.current.handleDelete());

      expect(result.current.saveError).toBe('Database error: disk I/O error');
    });

    it('inzwischen erreicht -> kein Backend-Aufruf, Nachweis-Text, Knopf danach gesperrt', async () => {
      const { result, params } = await openForm();
      mockGetEventSendStatus.mockResolvedValue(REACHED);
      act(() => result.current.setDeleteConfirmOpen(true));

      await act(() => result.current.handleDelete());

      expect(mockDeleteEvent).not.toHaveBeenCalled();
      expect(mockCancelAndDeleteEvent).not.toHaveBeenCalled();
      expect(result.current.saveError).toBe(NACHWEIS);
      expect(result.current.cancelledDeleteBlock).toBe('invited');
      expect(result.current.deleteConfirmOpen).toBe(false);
      expect(result.current.isDeleting).toBe(false);
      expect(params.onOpenChange).not.toHaveBeenCalled();

      // Die Sperre gegen Doppelklick ist wieder frei.
      const before = mockGetEventSendStatus.mock.calls.length;
      await act(() => result.current.handleDelete());
      expect(mockGetEventSendStatus).toHaveBeenCalledTimes(before + 1);
    });

    it('erreicht -> cancelledDeleteBlock „invited“', async () => {
      const { result } = await openForm(REACHED);
      expect(result.current.cancelledDeleteBlock).toBe('invited');
      expect(result.current.deleteIsCancelAndDelete).toBe(false);
    });

    it('Status fehlt -> „unknown“, ohne Absage anzukündigen', async () => {
      mockGetEventSendStatus.mockReturnValue(new Promise(() => undefined));
      const params = makeParams({
        event: { ...mockEvent, status: 'CANCELLED' },
        eventMemberIds: [1],
      });
      const { result } = renderHook(() => useEventForm(params));
      await waitFor(() => expect(result.current.title).toBe(mockEvent.title));

      expect(result.current.deleteIsCancelAndDelete).toBe(false);
      expect(result.current.cancelledDeleteBlock).toBe('unknown');
    });

    it('Öffnen der Rückfrage sperrt den Knopf nicht, auch nicht nach dem Abbrechen', async () => {
      const { result } = await openForm();
      mockGetEventSendStatus.mockReturnValue(new Promise(() => undefined));

      act(() => result.current.setDeleteConfirmOpen(true));
      expect(result.current.cancelledDeleteBlock).toBeNull();
      act(() => result.current.setDeleteConfirmOpen(false));
      expect(result.current.cancelledDeleteBlock).toBeNull();
    });

    it('Gegenprobe: nicht abgesagt und Statusabfrage gescheitert -> weiter Absagen', async () => {
      const { result } = await openForm(NEVER_INVITED, 'CONFIRMED');
      mockGetEventSendStatus.mockRejectedValue('Datenbank gesperrt');

      await act(() => result.current.handleDelete());

      expect(mockCancelAndDeleteEvent).toHaveBeenCalledWith(mockEvent.id);
      expect(mockDeleteEvent).not.toHaveBeenCalled();
    });
  });

  describe('während des Löschens', () => {
    /** Termin mit versendeter Einladung, „Absagen und löschen“ bleibt hängen. */
    async function renderDeletable() {
      mockGetEventSendStatus.mockResolvedValue({ ...NEVER_INVITED, has_sent_request: true });
      mockCancelAndDeleteEvent.mockImplementation(() => new Promise(() => undefined));
      const params = makeParams({ event: mockEvent, eventMemberIds: [1] });
      const view = renderHook(() => useEventForm(params));
      await waitFor(() => expect(view.result.current.title).toBe(mockEvent.title));
      return { ...view, params };
    }

    async function startDelete(form: () => ReturnType<typeof useEventForm>) {
      act(() => void form().handleDelete());
      await waitFor(() => expect(mockCancelAndDeleteEvent).toHaveBeenCalled());
    }

    it.each(['handleSave', 'handleSaveAndSend', 'handleOpenSend'] as const)(
      '%s tut nichts',
      async (handler) => {
        const { result, params } = await renderDeletable();
        await startDelete(() => result.current);

        await act(() => result.current[handler]());

        expect(mockUpdateEvent).not.toHaveBeenCalled();
        expect(result.current.sendDialogOpen).toBe(false);
        expect(params.onOpenChange).not.toHaveBeenCalled();
      },
    );

    it('handleKeepMine lässt den Konflikt stehen und speichert nicht', async () => {
      mockUpdateEvent.mockResolvedValueOnce({
        kind: 'conflict',
        sequence: 7,
        status: 'TENTATIVE',
      });
      const { result } = await renderDeletable();
      await act(() => result.current.handleSave());
      await startDelete(() => result.current);

      await act(() => result.current.handleKeepMine());

      expect(mockUpdateEvent).toHaveBeenCalledOnce();
      expect(result.current.conflict).not.toBeNull();
    });
  });

  describe('Löschdialog nach Versand aus dem offenen Fenster', () => {
    it('lädt den Versandstand beim Öffnen neu und kündigt Absagen an', async () => {
      mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
      const { result } = renderHook(() => useEventForm(makeParams({ event: mockEvent })));
      await waitFor(() => expect(result.current.deleteIsCancelAndDelete).toBe(false));

      mockGetEventSendStatus.mockResolvedValue({ ...NEVER_INVITED, has_sent_request: true });
      await act(async () => {
        result.current.setDeleteConfirmOpen(true);
        await Promise.resolve();
      });

      expect(result.current.deleteConfirmOpen).toBe(true);
      expect(result.current.deleteIsCancelAndDelete).toBe(true);
    });

    it('kündigt Absagen auch an, solange der neue Stand unbekannt ist, danach nicht mehr', async () => {
      mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
      const { result } = renderHook(() => useEventForm(makeParams({ event: mockEvent })));
      await waitFor(() => expect(result.current.deleteIsCancelAndDelete).toBe(false));

      let answer: (s: EventSendStatus) => void = () => {};
      mockGetEventSendStatus.mockReturnValue(
        new Promise<EventSendStatus>((resolve) => {
          answer = resolve;
        }),
      );
      act(() => result.current.setDeleteConfirmOpen(true));
      expect(result.current.deleteIsCancelAndDelete).toBe(true);

      await act(async () => {
        answer(NEVER_INVITED);
        await Promise.resolve();
      });
      expect(result.current.deleteIsCancelAndDelete).toBe(false);
    });
  });

  describe('verspätete Antworten auf die Abfrage des Löschdialogs', () => {
    const INVITED: EventSendStatus = { ...NEVER_INVITED, has_sent_request: true };

    function pendingAnswer() {
      let answer: (s: EventSendStatus) => void = () => {};
      const promise = new Promise<EventSendStatus>((resolve) => {
        answer = resolve;
      });
      return { promise, answer: (s: EventSendStatus) => answer(s) };
    }

    async function openedForm() {
      mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
      mockGetEventMembers.mockResolvedValue([]);
      const params = makeParams({ event: mockEvent });
      const rendered = renderHook((p: UseEventFormParams) => useEventForm(p), {
        initialProps: params,
      });
      await waitFor(() => expect(rendered.result.current.deleteIsCancelAndDelete).toBe(false));
      return { ...rendered, params };
    }

    it('verwirft die Antwort eines anderen Termins', async () => {
      const { result, rerender, params } = await openedForm();
      const old = pendingAnswer();
      mockGetEventSendStatus.mockReturnValueOnce(old.promise);
      act(() => result.current.setDeleteConfirmOpen(true));

      mockGetEventSendStatus.mockResolvedValue(INVITED);
      rerender({ ...params, event: { ...mockEvent, id: mockEvent.id + 1 } });
      await waitFor(() => expect(result.current.sendStatus).toEqual(INVITED));

      await act(async () => {
        old.answer(NEVER_INVITED);
        await old.promise;
      });

      expect(result.current.sendStatus).toEqual(INVITED);
      expect(result.current.deleteIsCancelAndDelete).toBe(true);
    });

    it('verwirft die Antwort einer älteren Abfrage desselben Termins', async () => {
      const { result } = await openedForm();
      const older = pendingAnswer();
      const newer = pendingAnswer();
      mockGetEventSendStatus.mockReturnValueOnce(older.promise).mockReturnValueOnce(newer.promise);
      act(() => result.current.setDeleteConfirmOpen(true));
      act(() => result.current.setDeleteConfirmOpen(false));
      act(() => result.current.setDeleteConfirmOpen(true));

      await act(async () => {
        newer.answer(INVITED);
        await newer.promise;
      });
      await act(async () => {
        older.answer(NEVER_INVITED);
        await older.promise;
      });

      expect(result.current.sendStatus).toEqual(INVITED);
      expect(result.current.deleteIsCancelAndDelete).toBe(true);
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

  describe('erwartete Sequenz (D-14)', () => {
    const EVENT = { ...mockEvent, sequence: 3 };

    async function renderEdit() {
      const params = makeParams({ event: EVENT, eventMemberIds: [1] });
      const view = renderHook(() => useEventForm(params));
      await waitFor(() => expect(view.result.current.title).toBe('Bandprobe'));
      act(() => view.result.current.setTitle('Neuer Titel'));
      return { ...view, params };
    }

    const save = (form: { current: ReturnType<typeof useEventForm> }) =>
      act(() => form.current.handleSave());

    it('das erste Speichern schickt die Sequenz und den Status der Prop', async () => {
      const { result } = await renderEdit();

      await save(result);

      expect(mockUpdateEvent.mock.lastCall?.[9]).toBe(EVENT.status);
      expect(mockUpdateEvent.mock.lastCall?.[11]).toBe(3);
    });

    it('conflict: nichts gilt als gespeichert, der Hook hält den Konflikt', async () => {
      mockUpdateEvent.mockResolvedValue({ kind: 'conflict', sequence: 7, status: 'CONFIRMED' });
      const { result, params } = await renderEdit();

      await save(result);

      expect(result.current.conflict).toMatchObject({ sequence: 7, status: 'CONFIRMED' });
      expect(result.current.saveError).toBeNull();
      expect(params.onSaved).not.toHaveBeenCalled();
      expect(params.onOpenChange).not.toHaveBeenCalled();
      expect(mockToastSuccess).not.toHaveBeenCalled();
    });

    it('gone: Hinweis im Dialog, Eingaben bleiben, die Liste lädt neu', async () => {
      mockUpdateEvent.mockResolvedValue({ kind: 'gone' });
      const { result, params } = await renderEdit();

      await save(result);

      expect(result.current.saveError).toBe(
        'Der Termin wurde inzwischen gelöscht. Deine Eingaben sind noch da, sie lassen sich hier aber nicht mehr speichern.',
      );
      expect(result.current.title).toBe('Neuer Titel');
      expect(params.onSaved).toHaveBeenCalledOnce();
      expect(params.onOpenChange).not.toHaveBeenCalled();
      expect(mockToastSuccess).not.toHaveBeenCalled();
    });
  });
});

// Die Meldung „Erneut senden“ hält das `onSent` des Termins fest, aus dem gesendet wurde.
describe('useEventForm: Versandstand nach einem Terminwechsel', () => {
  const OTHER = { ...mockEvent, id: 2, uid: 'anderer', title: 'Anderer Termin' };
  const SENT: EventSendStatus = {
    ...NEVER_INVITED,
    last_sent_at: '2026-01-01T10:00:00.000Z',
    has_sent_request: true,
  };

  beforeEach(() => {
    vi.clearAllMocks();
    mockGetEventSendStatus.mockReset();
    mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
  });

  async function renderA() {
    const params = makeParams({ event: mockEvent, eventMemberIds: [1] });
    const view = renderHook((p: UseEventFormParams) => useEventForm(p), { initialProps: params });
    await waitFor(() => expect(view.result.current.sendStatus).toEqual(NEVER_INVITED));
    return { ...view, params };
  }

  it('ein später Aufruf für A fragt nicht ab und lässt B unberührt', async () => {
    const { result, rerender, params } = await renderA();
    const sentForA = result.current.handleSent;
    rerender({ ...params, open: false });
    rerender({ ...params, event: OTHER });
    await waitFor(() => expect(result.current.title).toBe('Anderer Termin'));
    await waitFor(() => expect(result.current.sendStatus).toEqual(NEVER_INVITED));
    act(() => result.current.setSendDialogOpen(true));
    mockGetEventSendStatus.mockClear();
    mockGetEventSendStatus.mockResolvedValue(SENT);

    await act(async () => {
      sentForA();
      await Promise.resolve();
    });

    expect(mockGetEventSendStatus).not.toHaveBeenCalled();
    expect(result.current.sendStatus).toEqual(NEVER_INVITED);
    expect(result.current.sendDialogOpen).toBe(true);
  });

  it('eine Antwort für A, die erst bei B eintrifft, wird verworfen', async () => {
    const { result, rerender, params } = await renderA();
    let answer!: (s: EventSendStatus) => void;
    mockGetEventSendStatus.mockReturnValueOnce(new Promise((r) => (answer = r)));
    act(() => result.current.handleSent());
    // B liest seine Teilnehmer noch: Bis dahin hat sein Öffnen nichts Neues abgefragt.
    mockGetEventMembers.mockReturnValueOnce(new Promise(() => undefined));
    rerender({ ...params, event: OTHER, eventMemberIds: undefined });
    await waitFor(() => expect(result.current.title).toBe('Anderer Termin'));

    await act(async () => {
      answer(SENT);
      await Promise.resolve();
    });

    expect(result.current.sendStatus).not.toEqual(SENT);
  });

  it('beim offenen Termin wird der Stand übernommen', async () => {
    const { result } = await renderA();
    mockGetEventSendStatus.mockResolvedValue(SENT);

    await act(async () => {
      result.current.handleSent();
      await Promise.resolve();
    });

    expect(result.current.sendStatus).toEqual(SENT);
  });
});
