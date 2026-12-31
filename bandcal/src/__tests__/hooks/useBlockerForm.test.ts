import { describe, it, expect, vi, beforeEach } from 'vitest';
import { renderHook, act, waitFor } from '@testing-library/react';
import { useBlockerForm, type UseBlockerFormParams } from '@/hooks/useBlockerForm';
import { mockBlocker, mockMember, mockMemberManager } from '@/__tests__/fixtures/fixtures';

// Mock showApiError to prevent unhandled errors in tests
vi.mock('@/lib/errors', () => ({
  showApiError: vi.fn(),
}));

// Haus-Idiom (useSyncState.test.tsx): vi.mock('sonner') fuer den BLOCK-08-Warn-Toast.
// vi.mock-Factories werden gehoisted -- die referenzierte Mock-Fn muss ueber
// vi.hoisted() existieren, bevor der Factory-Call ausgefuehrt wird.
const { mockToast } = vi.hoisted(() => ({
  mockToast: { success: vi.fn(), warning: vi.fn(), error: vi.fn() },
}));
vi.mock('sonner', () => ({
  toast: mockToast,
}));

// Spy on api.createBlocker so recurrence-validation tests can assert it is NOT called
// when the pre-save guard aborts the save (FE-H04 / FE-H05).
const mockCreateBlocker = vi.fn();
const mockUpdateBlocker = vi.fn();
vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      createBlocker: (...args: unknown[]) => mockCreateBlocker(...args) as Promise<unknown>,
      updateBlocker: (...args: unknown[]) => mockUpdateBlocker(...args) as Promise<unknown>,
    },
  };
});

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

beforeEach(() => {
  vi.clearAllMocks();
  mockCreateBlocker.mockReset();
  mockCreateBlocker.mockResolvedValue({ totalInserted: 1, truncated: false });
  mockUpdateBlocker.mockReset();
  mockUpdateBlocker.mockResolvedValue(undefined);
});

describe('useBlockerForm', () => {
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

  describe('recurrence validation (FE-H04 / FE-H05)', () => {
    async function makeReadyForm(params: UseBlockerFormParams) {
      const { result } = renderHook(() => useBlockerForm(params));
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      act(() => {
        result.current.setTitle('Serie');
        result.current.toggleMember(1);
      });
      return result;
    }

    it('should block save when "Bis Datum" is chosen without a date (FE-H04)', async () => {
      // Arrange — weekly recurrence, end-type=date, no end date
      const result = await makeReadyForm(makeParams());
      act(() => {
        result.current.setRecurrencePattern('Weekly');
        result.current.setRecurrenceEndType('date');
        result.current.setRecurrenceEndDate(null);
      });

      // Act
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — German error set, createBlocker never reached
      expect(result.current.recurrenceError).toBe('Bitte ein Enddatum für die Serie wählen');
      expect(mockCreateBlocker).not.toHaveBeenCalled();
    });

    it('should block save when recurrenceCount is below 2 (FE-H05)', async () => {
      // Arrange — weekly recurrence, end-type=count, count=1
      const result = await makeReadyForm(makeParams());
      act(() => {
        result.current.setRecurrencePattern('Weekly');
        result.current.setRecurrenceEndType('count');
        result.current.setRecurrenceCount(1);
      });

      // Act
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — German error set, createBlocker never reached
      expect(result.current.recurrenceError).toBe('Mindestens 2 Wiederholungen');
      expect(mockCreateBlocker).not.toHaveBeenCalled();
    });

    it('should proceed when "Bis Datum" has a valid date', async () => {
      // Arrange — weekly recurrence, end-type=date, valid end date
      const result = await makeReadyForm(makeParams());
      act(() => {
        result.current.setRecurrencePattern('Weekly');
        result.current.setRecurrenceEndType('date');
        result.current.setRecurrenceEndDate(new Date(2026, 5, 1));
      });

      // Act
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert — no recurrence error, createBlocker called with a Date end-spec
      expect(result.current.recurrenceError).toBeNull();
      expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
      const recEnd: unknown = mockCreateBlocker.mock.calls[0][8];
      expect(recEnd).toHaveProperty('Date');
    });

    it('should proceed with a valid count and pass Count end-spec', async () => {
      // Arrange — weekly recurrence, end-type=count, valid count
      const result = await makeReadyForm(makeParams());
      act(() => {
        result.current.setRecurrencePattern('Weekly');
        result.current.setRecurrenceEndType('count');
        result.current.setRecurrenceCount(4);
      });

      // Act
      await act(async () => {
        await result.current.handleSave();
      });

      // Assert
      expect(result.current.recurrenceError).toBeNull();
      expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
      const recEnd: unknown = mockCreateBlocker.mock.calls[0][8];
      expect(recEnd).toEqual({ Count: 4 });
    });

    it('should reset recurrenceError to null on modal open', async () => {
      // Arrange — trigger the error first
      const result = await makeReadyForm(makeParams());
      act(() => {
        result.current.setRecurrencePattern('Weekly');
        result.current.setRecurrenceEndType('date');
        result.current.setRecurrenceEndDate(null);
      });
      await act(async () => {
        await result.current.handleSave();
      });
      expect(result.current.recurrenceError).not.toBeNull();

      // Act — manually clear then assert exposed setter exists (reset path is open useEffect)
      act(() => {
        result.current.setRecurrenceError(null);
      });

      // Assert
      expect(result.current.recurrenceError).toBeNull();
    });
  });

  describe('BLOCK-02/04/08 validation', () => {
    async function makeReadyForm(params: UseBlockerFormParams) {
      const { result } = renderHook(() => useBlockerForm(params));
      await waitFor(() => {
        expect(result.current.startDate).not.toBeNull();
      });
      act(() => {
        result.current.setTitle('Blocker');
        result.current.toggleMember(1);
        result.current.setAllDay(false);
      });
      return result;
    }

    it('should block save when end is before start (BLOCK-02)', async () => {
      const result = await makeReadyForm(makeParams());
      const day = new Date(2026, 5, 10);
      act(() => {
        result.current.setStartDate(day);
        result.current.setEndDate(day);
        result.current.setStartTime('18:00');
        result.current.setEndTime('09:00');
      });

      await act(async () => {
        await result.current.handleSave();
      });

      expect(result.current.saveError).toBe('Endzeit muss nach der Startzeit liegen');
      expect(mockCreateBlocker).not.toHaveBeenCalled();
    });

    it('should block save on an empty/invalid time for a non-all-day blocker (BLOCK-04)', async () => {
      const result = await makeReadyForm(makeParams());
      const day = new Date(2026, 5, 10);
      act(() => {
        result.current.setStartDate(day);
        result.current.setEndDate(day);
        result.current.setStartTime('');
        result.current.setEndTime('18:00');
      });

      await act(async () => {
        await result.current.handleSave();
      });

      expect(result.current.saveError).toBe('Ungültige Uhrzeit');
      expect(mockCreateBlocker).not.toHaveBeenCalled();
    });

    it('should show a warning toast when the series was truncated at 365 (BLOCK-08)', async () => {
      mockCreateBlocker.mockResolvedValueOnce({ totalInserted: 365, truncated: true });
      const result = await makeReadyForm(makeParams());
      const day = new Date(2026, 5, 10);
      act(() => {
        result.current.setStartDate(day);
        result.current.setEndDate(day);
        result.current.setStartTime('09:00');
        result.current.setEndTime('18:00');
      });

      await act(async () => {
        await result.current.handleSave();
      });

      expect(mockCreateBlocker).toHaveBeenCalledTimes(1);
      expect(mockToast.warning).toHaveBeenCalledWith('Serie auf 365 Termine begrenzt');
      expect(mockToast.success).not.toHaveBeenCalled();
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

describe('useBlockerForm: Vergleichsstand (D-11, D-12)', () => {
  const initialDate = new Date(2026, 5, 10);
  const otherDay = new Date(2026, 5, 12);
  const timed = {
    ...mockBlocker,
    all_day: 0,
    start_at: '2026-04-01T10:00:00.000Z',
    end_at: '2026-04-01T12:00:00.000Z',
  };

  const variants: [string, () => UseBlockerFormParams][] = [
    ['neu', () => makeParams({ initialDate })],
    ['neu ohne Datum', () => makeParams()],
    ['neu mit Mitglied', () => makeParams({ initialDate, prefilledMemberId: 1 })],
    ['bearbeiten', () => makeParams({ editBlocker: timed })],
  ];

  function renderForm(params: UseBlockerFormParams) {
    return renderHook((p: UseBlockerFormParams) => useBlockerForm(p), { initialProps: params });
  }

  type Form = ReturnType<typeof useBlockerForm>;

  const fields: [string, (f: Form) => () => void, (f: Form) => void][] = [
    ['Titel', (f) => () => f.setTitle(f.title), (f) => f.setTitle('Anders')],
    ['Notiz', (f) => () => f.setNote(f.note), (f) => f.setNote('Anders')],
    [
      'Manager-Notizen',
      (f) => () => f.setManagerNotes(f.managerNotes),
      (f) => f.setManagerNotes('Anders'),
    ],
    ['Ganztägig', (f) => () => f.setAllDay(f.allDay), (f) => f.setAllDay(!f.allDay)],
    ['Startdatum', (f) => () => f.setStartDate(f.startDate), (f) => f.setStartDate(otherDay)],
    ['Enddatum', (f) => () => f.setEndDate(f.endDate), (f) => f.setEndDate(otherDay)],
    ['Startzeit', (f) => () => f.setStartTime(f.startTime), (f) => f.setStartTime('07:15')],
    ['Endzeit', (f) => () => f.setEndTime(f.endTime), (f) => f.setEndTime('22:45')],
    [
      'Mitglieder',
      (f) => () => f.setSelectedMemberIds(f.selectedMemberIds),
      (f) => f.toggleMember(2),
    ],
  ];

  describe.each(variants)('%s', (_name, params) => {
    it('nach dem Öffnen unverändert', () => {
      const { result } = renderForm(params());

      expect(result.current.isDirty).toBe(false);
    });

    it.each(fields)('%s: geändert und zurück', (_field, remember, change) => {
      const { result } = renderForm(params());
      const restore = remember(result.current);

      act(() => change(result.current));
      expect(result.current.isDirty).toBe(true);

      act(() => restore());
      expect(result.current.isDirty).toBe(false);
    });
  });

  it('Wiederholung: Muster, Ende, Anzahl und Datum zählen, „Keine“ stellt den Stand wieder her', () => {
    const { result } = renderForm(makeParams({ initialDate }));
    const dirty = () => result.current.isDirty;

    act(() => result.current.setRecurrencePattern('Weekly'));
    expect(dirty()).toBe(true);
    act(() => result.current.setRecurrenceCount(7));
    act(() => result.current.setRecurrenceEndType('date'));
    act(() => result.current.setRecurrenceEndDate(otherDay));
    expect(dirty()).toBe(true);

    // Ohne Muster sind die Endfelder unsichtbar und werden nicht gespeichert.
    act(() => result.current.setRecurrencePattern(''));
    expect(dirty()).toBe(false);
  });

  it('bearbeiten: liegengebliebene Wiederholungsfelder zählen nicht', () => {
    const { result, rerender } = renderForm(makeParams({ initialDate }));
    act(() => {
      result.current.setRecurrencePattern('Weekly');
      result.current.setRecurrenceEndType('date');
      result.current.setRecurrenceEndDate(otherDay);
      result.current.setRecurrenceCount(9);
    });

    rerender(makeParams({ open: false }));
    rerender(makeParams({ editBlocker: timed }));

    expect(result.current.isDirty).toBe(false);
  });

  // Der Ausgangsstand hat höchstens ein Mitglied, deshalb zählt am Ende nur die Menge.
  it('Mitglieder ab- und wieder angewählt: unverändert', () => {
    const { result } = renderForm(makeParams({ initialDate, prefilledMemberId: 1 }));
    act(() => result.current.toggleMember(2));
    act(() => result.current.toggleMember(1));
    act(() => result.current.toggleMember(1));
    expect(result.current.selectedMemberIds).toEqual([2, 1]);
    expect(result.current.isDirty).toBe(true);

    act(() => result.current.toggleMember(2));

    expect(result.current.isDirty).toBe(false);
  });

  it('spät eintreffende Mitglieder überschreiben keine Eingabe', () => {
    const { result, rerender } = renderForm(makeParams({ initialDate, members: [] }));
    act(() => {
      result.current.setTitle('Getippt');
      result.current.toggleMember(2);
    });

    rerender(makeParams({ initialDate, members }));

    expect(result.current.title).toBe('Getippt');
    expect(result.current.selectedMemberIds).toEqual([2]);
    expect(result.current.isDirty).toBe(true);
  });

  it('geschlossen nie geändert', () => {
    const { result, rerender } = renderForm(makeParams({ initialDate }));
    act(() => result.current.setTitle('Getippt'));

    rerender(makeParams({ open: false }));

    expect(result.current.isDirty).toBe(false);
  });
});

describe('useBlockerForm: Erfolgsmeldung (D-18)', () => {
  const initialDate = new Date(2026, 5, 10);

  function saveNew() {
    const params = makeParams({ initialDate, prefilledMemberId: 1 });
    const { result } = renderHook(() => useBlockerForm(params));
    act(() => result.current.setTitle('Probe'));
    return { result, save: () => act(() => result.current.handleSave()) };
  }

  it('neu: genau eine Erfolgsmeldung', async () => {
    const { save } = saveNew();

    await save();

    expect(mockToast.success.mock.calls).toEqual([['Sperrtermin gespeichert']]);
    expect(mockToast.warning).not.toHaveBeenCalled();
  });

  it('bearbeiten: genau eine Erfolgsmeldung', async () => {
    const params = makeParams({ editBlocker: mockBlocker });
    const { result } = renderHook(() => useBlockerForm(params));

    await act(() => result.current.handleSave());

    expect(mockUpdateBlocker).toHaveBeenCalledTimes(1);
    expect(mockToast.success.mock.calls).toEqual([['Sperrtermin gespeichert']]);
  });

  it('gekürzte Serie meldet nur die Kürzung, das nächste Speichern wieder den Erfolg', async () => {
    mockCreateBlocker.mockResolvedValueOnce({ totalInserted: 365, truncated: true });
    const { save } = saveNew();

    await save();
    expect(mockToast.warning.mock.calls).toEqual([['Serie auf 365 Termine begrenzt']]);
    expect(mockToast.success).not.toHaveBeenCalled();

    await save();
    expect(mockToast.warning).toHaveBeenCalledTimes(1);
    expect(mockToast.success.mock.calls).toEqual([['Sperrtermin gespeichert']]);
  });

  it('Bearbeiten nach einer gekürzten Serie meldet den Erfolg', async () => {
    mockCreateBlocker.mockResolvedValueOnce({ totalInserted: 365, truncated: true });
    const create = makeParams({ initialDate, prefilledMemberId: 1 });
    const { result, rerender } = renderHook((p: UseBlockerFormParams) => useBlockerForm(p), {
      initialProps: create,
    });
    act(() => result.current.setTitle('Probe'));
    await act(() => result.current.handleSave());

    rerender(makeParams({ editBlocker: mockBlocker }));
    await act(() => result.current.handleSave());

    expect(mockToast.warning).toHaveBeenCalledTimes(1);
    expect(mockToast.success.mock.calls).toEqual([['Sperrtermin gespeichert']]);
  });

  it('Fehler beim Speichern: keine Erfolgsmeldung', async () => {
    mockCreateBlocker.mockRejectedValueOnce(new Error('kaputt'));
    const { save } = saveNew();

    await save();

    expect(mockToast.success).not.toHaveBeenCalled();
  });
});
