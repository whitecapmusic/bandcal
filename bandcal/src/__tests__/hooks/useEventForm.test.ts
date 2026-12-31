import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { useEventForm, type UseEventFormParams } from '@/hooks/useEventForm';
import { mockEvent, mockSettings } from '@/__tests__/fixtures/fixtures';
import { resetPendingDeletesForTests } from '@/lib/pendingDeletes';
import { resetSyncActivityForTests } from '@/lib/syncActivity';
import { EVENT_TYPE_COLORS, type EventSendStatus } from '@/lib/api';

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
    mockUpdateEvent.mockResolvedValue(undefined);
    mockCreateEvent.mockResolvedValue(99);
    mockCreateEventFromIcloud.mockResolvedValue(99);
    mockGetEventSendStatus.mockResolvedValue(NEVER_INVITED);
    mockCancelAndDeleteEvent.mockResolvedValue({
      succeeded: 1,
      failed: 0,
      skipped: 0,
      errors: [],
    });
    mockDeleteEvent.mockResolvedValue(undefined);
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

    // [D-13-Parität] Einzel-Forward akzeptiert Termine ohne Dauer (Backend
    // validate_event_input: end >= start); abgelehnt wird nur end < start.
    describe('Null-Dauer (D-13)', () => {
      const zeroDuration = {
        title: 'iCloud Gig',
        startAt: '2026-04-10T20:00:00.000Z',
        endAt: '2026-04-10T20:00:00.000Z',
        location: 'Club XYZ',
        description: 'Support act',
        icloudEventId: 42,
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
      icloudEventId: 42,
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
      );
      expect(mockCreateEvent).not.toHaveBeenCalled();
      expect(params.onSaved).toHaveBeenCalledTimes(1);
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
});
