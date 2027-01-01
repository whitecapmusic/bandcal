import { describe, it, expect, vi, beforeEach } from 'vitest';
import { act, render, screen, waitFor, fireEvent, within } from '@testing-library/react';
import { toast } from 'sonner';
import { EventModal } from '@/components/events/EventModal';
import { mockEvent, mockMember, mockSettings } from '@/__tests__/fixtures/fixtures';
import type { BandEvent, EventSendStatus, Member } from '@/lib/api';

// D-13: die Naht EventModal -> useEventForm -> useModalForm -> SendDialog. Was verschickt
// wird, ist das, was im Dialog steht.

/** Backend-Aufrufe in der Reihenfolge ihres Eintreffens. */
const calls: string[] = [];
const mockUpdateEvent = vi.fn();
const mockListEvents = vi.fn();
const mockGetEventSendStatus = vi.fn();
const mockSendEventInvitation = vi.fn();
const cancelDialogProps = vi.fn();

vi.mock('@/hooks/useSettings', () => ({
  useSettings: () => ({
    settings: mockSettings,
    loading: false,
    refreshSettings: vi.fn(),
    applyLocalSettingsPatch: vi.fn(),
  }),
}));

vi.mock('@/lib/errors', () => ({ showApiError: vi.fn() }));
// Der offene Sendedialog lädt nach jedem Sync-Ende neu.
vi.mock('@/hooks/useSyncState', () => ({
  useSyncState: () => ({ isSyncing: false, caldavSyncError: null }),
}));
vi.mock('@/components/events/CancelDialog', () => ({
  CancelDialog: (props: { eventMemberIds?: number[] }) => {
    cancelDialogProps(props);
    return null;
  },
}));
vi.mock('@tauri-apps/api/event', () => ({ listen: () => Promise.resolve(vi.fn()) }));
vi.mock('sonner', () => ({
  toast: { success: vi.fn(), warning: vi.fn(), error: vi.fn(), info: vi.fn() },
}));

const secondMember: Member = { ...mockMember, id: 3, name: 'Tom Trommler', tags: null };

vi.mock('@/lib/api', async (importOriginal) => {
  const original = await importOriginal<typeof import('@/lib/api')>();
  return {
    ...original,
    api: {
      ...original.api,
      getSettings: () => Promise.resolve(mockSettings),
      listMembers: () => Promise.resolve([mockMember, secondMember]),
      checkConflicts: () => Promise.resolve([]),
      checkSendConflicts: () => Promise.resolve([]),
      updateEvent: (...args: unknown[]) => {
        calls.push('update_event');
        return mockUpdateEvent(...args) as Promise<unknown>;
      },
      listEvents: () => {
        calls.push('list_events');
        return mockListEvents() as Promise<BandEvent[]>;
      },
      getEventSendStatus: (...args: unknown[]) => {
        calls.push('get_event_send_status');
        return mockGetEventSendStatus(...args) as Promise<EventSendStatus>;
      },
      sendEventInvitation: (...args: unknown[]) => {
        calls.push('send_event_invitation');
        return mockSendEventInvitation(...args) as Promise<unknown>;
      },
    },
  };
});

const NOT_SENT: EventSendStatus = {
  last_sent_at: null,
  has_pending_update: false,
  has_sent_request: false,
  has_current_recipient: false,
  has_pending_member: false,
  method: null,
  recipients: [],
};

const SAVE_AND_SEND = 'Speichern und senden';
const SAVED = { kind: 'saved', sequence: 1, skippedMemberIds: [] };
const SENT: EventSendStatus = {
  ...NOT_SENT,
  last_sent_at: '2026-01-01T10:00:00.000Z',
  has_sent_request: true,
};
const RELOAD_FAILED = 'Gespeichert. Der Sendedialog konnte nicht geöffnet werden.';
const TYPED_MEANWHILE =
  'Termin gespeichert. Du hast inzwischen weitergeschrieben, bitte noch einmal „Speichern und senden“ wählen.';

const tick = () => act(() => new Promise<void>((r) => setTimeout(r, 0)));

/** Versprechen, das der Test von außen erfüllt. */
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((r) => {
    resolve = r;
  });
  return { promise, resolve };
}

async function renderModal(event: BandEvent = mockEvent, memberIds: number[] = [1]) {
  const onOpenChange = vi.fn();
  const onSaved = vi.fn();
  const modal = (open: boolean, shown: BandEvent) => (
    <EventModal
      open={open}
      onOpenChange={onOpenChange}
      event={shown}
      eventMemberIds={memberIds}
      onSaved={onSaved}
    />
  );
  const view = render(modal(true, event));
  await tick();
  calls.length = 0;
  return {
    onOpenChange,
    onSaved,
    rerender: (open: boolean, shown: BandEvent = event) => view.rerender(modal(open, shown)),
  };
}

const titleInput = () => screen.getByPlaceholderText('Titel eingeben');

function typeTitle(value: string) {
  fireEvent.change(titleInput(), { target: { value } });
}

const button = (name: string) => screen.getByRole('button', { name });
const sendDialog = () => screen.queryByRole('alertdialog');

async function clickAndSettle(name: string) {
  fireEvent.click(button(name));
  await tick();
}

/** `list_events` liefert den Stand, den der letzte `update_event` geschrieben hat. */
function savedRows(): BandEvent[] {
  const args = mockUpdateEvent.mock.lastCall as unknown[] | undefined;
  return [
    args ? { ...mockEvent, title: args[1] as string, sequence: 1 } : mockEvent,
    { ...mockEvent, id: 2, uid: 'anderer', title: 'Anderer Termin' },
  ];
}

beforeEach(() => {
  vi.clearAllMocks();
  calls.length = 0;
  mockUpdateEvent.mockResolvedValue(SAVED);
  // reset statt clear: nicht verbrauchte `…Once` gehörten sonst dem nächsten Fall.
  mockListEvents.mockReset();
  mockListEvents.mockImplementation(() => Promise.resolve(savedRows()));
  mockGetEventSendStatus.mockResolvedValue(NOT_SENT);
  mockSendEventInvitation.mockResolvedValue({ succeeded: 1, failed: 0, skipped: 0, errors: [] });
});

describe('EventModal: Speichern und senden (D-13)', () => {
  // D-19/D-24: Nur has_sent_request heißt „eingeladen“. last_sent_at steht auch nach einem
  // komplett abgelehnten Versand.
  it.each([
    ['Einladung senden', 'nie versendet', NOT_SENT],
    [
      'Einladung senden',
      'nur gescheiterter Versand',
      {
        ...NOT_SENT,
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
      },
    ],
    ['Update senden', 'eingeladen', { ...NOT_SENT, has_sent_request: true }],
  ])('unverändert heißt der Knopf „%s“ (%s) und speichert nicht', async (label, _fall, status) => {
    mockGetEventSendStatus.mockResolvedValue(status);
    await renderModal();
    expect(screen.queryByRole('button', { name: SAVE_AND_SEND })).not.toBeInTheDocument();

    await clickAndSettle(label);

    expect(sendDialog()).toHaveTextContent('Bandprobe');
    expect(mockUpdateEvent).not.toHaveBeenCalled();
  });

  it('speichert, liest neu und öffnet dann den Sendedialog mit dem neuen Titel', async () => {
    const { onOpenChange, onSaved } = await renderModal();
    typeTitle('Neuer Titel');

    await clickAndSettle(SAVE_AND_SEND);

    expect(calls.slice(0, 2)).toEqual(['update_event', 'list_events']);
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Neuer Titel');
    expect(toast.success).toHaveBeenCalledTimes(1);
    expect(toast.success).toHaveBeenCalledWith('Termin gespeichert');
    expect(toast.warning).not.toHaveBeenCalled();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(mockSendEventInvitation).not.toHaveBeenCalled();
  });

  it('abgelehntes Speichern: Fehler im Dialog, nichts wird gesendet', async () => {
    mockUpdateEvent.mockRejectedValue('Datenbank gesperrt');
    const { onSaved } = await renderModal();
    typeTitle('Neuer Titel');

    await clickAndSettle(SAVE_AND_SEND);

    expect(screen.getByText('Datenbank gesperrt')).toBeInTheDocument();
    expect(sendDialog()).not.toBeInTheDocument();
    expect(mockSendEventInvitation).not.toHaveBeenCalled();
    expect(mockListEvents).not.toHaveBeenCalled();
    expect(onSaved).not.toHaveBeenCalled();
    expect(button(SAVE_AND_SEND)).toBeEnabled();
  });

  it('ungültige Eingabe: Hinweis am Feld, kein Sendedialog', async () => {
    await renderModal();
    typeTitle('');

    await clickAndSettle(SAVE_AND_SEND);

    expect(titleInput()).toHaveAttribute('aria-invalid', 'true');
    expect(sendDialog()).not.toBeInTheDocument();
    expect(mockUpdateEvent).not.toHaveBeenCalled();
  });

  it('geänderte Teilnehmer: beide Dialoge kennen den neuen Kreis', async () => {
    await renderModal();
    fireEvent.click(screen.getByRole('button', { name: /^Teilnehmer/ }));
    fireEvent.click(await screen.findByRole('button', { name: /Tom Trommler/ }));

    await clickAndSettle(SAVE_AND_SEND);

    expect(mockUpdateEvent.mock.lastCall?.[10]).toEqual([1, 3]);
    expect(cancelDialogProps.mock.lastCall?.[0]).toMatchObject({ eventMemberIds: [1, 3] });
    // Der Sendedialog fragt seine Empfänger erst nach dem Speichern ab.
    expect(sendDialog()).toBeInTheDocument();
    expect(calls.lastIndexOf('get_event_send_status')).toBeGreaterThan(
      calls.indexOf('update_event'),
    );
  });

  it.each([
    ['list_events scheitert', () => mockListEvents.mockRejectedValue('weg')],
    ['der Termin fehlt', () => mockListEvents.mockResolvedValue([])],
  ])('%s: Meldung, kein Dialog, nichts Ungespeichertes', async (_name, breakReload) => {
    breakReload();
    const { onOpenChange, onSaved } = await renderModal();
    typeTitle('Neuer Titel');

    await clickAndSettle(SAVE_AND_SEND);

    expect(toast.warning).toHaveBeenCalledWith(RELOAD_FAILED);
    expect(sendDialog()).not.toBeInTheDocument();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(screen.queryByRole('button', { name: SAVE_AND_SEND })).not.toBeInTheDocument();
    fireEvent.click(button('Abbrechen'));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(sendDialog()).not.toBeInTheDocument();
  });

  it('nach gescheitertem Neuladen öffnet „Einladung senden“ erst mit frischem Stand', async () => {
    mockListEvents.mockRejectedValueOnce('weg').mockRejectedValueOnce('weg');
    await renderModal();
    typeTitle('Neuer Titel');
    await clickAndSettle(SAVE_AND_SEND);

    await clickAndSettle('Einladung senden');
    expect(sendDialog()).not.toBeInTheDocument();
    expect(toast.warning).toHaveBeenLastCalledWith('Der Sendedialog konnte nicht geöffnet werden.');

    await clickAndSettle('Einladung senden');
    expect(sendDialog()).toHaveTextContent('Neuer Titel');
    expect(mockUpdateEvent).toHaveBeenCalledOnce();
  });

  it.each([
    ['Abbrechen', 'Abbrechen'],
    ['Senden', 'Senden'],
  ])('nach „%s“ im Sendedialog steht das Formular unverändert da', async (_name, leave) => {
    const { onOpenChange, onSaved, rerender } = await renderModal();
    typeTitle('Neuer Titel ');
    await clickAndSettle(SAVE_AND_SEND);
    const dialog = await screen.findByRole('alertdialog');

    fireEvent.click(within(dialog).getByRole('button', { name: leave }));
    await waitFor(() => expect(sendDialog()).not.toBeInTheDocument());
    // Der Elternteil lädt neu und behält seinen alten `editEvent`.
    rerender(true);
    await tick();

    expect(titleInput()).toHaveValue('Neuer Titel ');
    expect(onSaved).toHaveBeenCalledTimes(leave === 'Senden' ? 2 : 1);
    expect(onOpenChange).not.toHaveBeenCalled();
    fireEvent.click(button('Abbrechen'));
    expect(onOpenChange).toHaveBeenCalledWith(false);
    expect(sendDialog()).not.toBeInTheDocument();
  });

  it('Doppelklick speichert einmal', async () => {
    await renderModal();
    typeTitle('Neuer Titel');
    const save = button(SAVE_AND_SEND);

    fireEvent.click(save);
    fireEvent.click(save);
    await tick();

    expect(mockUpdateEvent).toHaveBeenCalledOnce();
  });

  it.each(['update_event', 'list_events'])(
    'weitergetippt, während %s hängt: bleibt ungespeichert, kein Sendedialog',
    async (hanging) => {
      const pending = deferred<unknown>();
      if (hanging === 'update_event') mockUpdateEvent.mockReturnValue(pending.promise);
      else mockListEvents.mockReturnValue(pending.promise);
      await renderModal();
      typeTitle('Abgeschickt');
      await clickAndSettle(SAVE_AND_SEND);

      typeTitle('Abgeschickt und mehr');
      await act(async () => {
        pending.resolve(hanging === 'update_event' ? SAVED : savedRows());
        await pending.promise;
      });
      await tick();

      expect(toast.warning).toHaveBeenCalledWith(TYPED_MEANWHILE);
      expect(sendDialog()).not.toBeInTheDocument();
      expect(titleInput()).toHaveValue('Abgeschickt und mehr');
      expect(button(SAVE_AND_SEND)).toBeEnabled();
      fireEvent.click(button('Abbrechen'));
      expect(await screen.findByRole('alertdialog')).toHaveTextContent('Änderungen verwerfen?');
    },
  );

  it('zurückgetippt auf den abgeschickten Stand gilt als gespeichert', async () => {
    const pending = deferred<typeof SAVED>();
    mockUpdateEvent.mockReturnValue(pending.promise);
    await renderModal();
    typeTitle('Abgeschickt');
    await clickAndSettle(SAVE_AND_SEND);

    typeTitle('Abgeschickt!');
    typeTitle('Abgeschickt');
    await act(async () => {
      pending.resolve(SAVED);
      await pending.promise;
    });

    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Abgeschickt');
    expect(toast.warning).not.toHaveBeenCalled();
  });

  it('wechselt während des Speicherns der Termin, öffnet kein Sendedialog', async () => {
    const pending = deferred<typeof SAVED>();
    mockUpdateEvent.mockReturnValue(pending.promise);
    const other: BandEvent = { ...mockEvent, id: 2, uid: 'anderer', title: 'Anderer Termin' };
    const { onSaved, rerender } = await renderModal();
    typeTitle('Neuer Titel');
    await clickAndSettle(SAVE_AND_SEND);

    rerender(true, other);
    await tick();
    await act(async () => {
      pending.resolve(SAVED);
      await pending.promise;
    });
    await tick();

    expect(sendDialog()).not.toBeInTheDocument();
    expect(titleInput()).toHaveValue('Anderer Termin');
    expect(onSaved).toHaveBeenCalledOnce();
    fireEvent.click(button('Abbrechen'));
    expect(sendDialog()).not.toBeInTheDocument();
  });

  it('beim erneuten Öffnen gilt wieder der übergebene Termin', async () => {
    const { rerender } = await renderModal();
    typeTitle('Neuer Titel');
    await clickAndSettle(SAVE_AND_SEND);
    fireEvent.click(within(sendDialog()!).getByRole('button', { name: 'Abbrechen' }));
    await tick();

    rerender(false);
    rerender(true);
    await tick();
    // Der Sendedialog zeigt sonst die Datenbankzeile; erst ohne sie ist das übergebene
    // Objekt zu sehen.
    mockListEvents.mockRejectedValue('weg');
    await clickAndSettle('Einladung senden');

    expect(titleInput()).toHaveValue('Bandprobe');
    expect(sendDialog()).toHaveTextContent('Bandprobe');
  });

  it('danach vergleicht „ohne Dauer“ mit dem neu gelesenen Termin (D-15)', async () => {
    // Der gespeicherte Stand hat keine Dauer mehr, die Prop noch zwei Stunden.
    mockListEvents.mockResolvedValue([{ ...mockEvent, end_at: mockEvent.start_at }]);
    await renderModal();
    typeTitle('Erste Änderung');
    await clickAndSettle(SAVE_AND_SEND);
    fireEvent.click(within(sendDialog()!).getByRole('button', { name: 'Abbrechen' }));
    await tick();

    fireEvent.change(screen.getByLabelText('Endzeit'), { target: { value: '19:00' } });
    await clickAndSettle('Speichern');

    expect(mockUpdateEvent).toHaveBeenCalledTimes(2);
  });
});

/** Argument 12 von `update_event`: die erwartete Sequenz. */
const expectedSequences = () => mockUpdateEvent.mock.calls.map((c) => c[11] as number);

async function closeSendDialog() {
  fireEvent.click(within(sendDialog()!).getByRole('button', { name: 'Abbrechen' }));
  await tick();
}

describe('EventModal: erwartete Sequenz (D-14, G6)', () => {
  const EVENT: BandEvent = { ...mockEvent, sequence: 3 };

  it.each([
    ['gelingt', () => mockListEvents.mockResolvedValue([{ ...EVENT, sequence: 4 }])],
    ['scheitert', () => mockListEvents.mockRejectedValue('weg')],
    // Ein Sync war schneller: Seine Sequenz darf nicht in den Aufruf wandern.
    ['liefert schon Neueres', () => mockListEvents.mockResolvedValue([{ ...EVENT, sequence: 9 }])],
  ])('Nachladen %s: das nächste Speichern schickt die eigene Sequenz', async (_name, arrange) => {
    arrange();
    mockUpdateEvent.mockResolvedValueOnce({ kind: 'saved', sequence: 4, skippedMemberIds: [] });
    const { onOpenChange } = await renderModal(EVENT);
    typeTitle('Erste Änderung');
    await clickAndSettle(SAVE_AND_SEND);
    if (sendDialog()) await closeSendDialog();

    typeTitle('Zweite Änderung');
    await clickAndSettle('Speichern');

    expect(expectedSequences()).toEqual([3, 4]);
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('ein fremder Konflikt nach gescheitertem Neuladen wird erkannt', async () => {
    mockListEvents.mockRejectedValue('weg');
    mockUpdateEvent
      .mockResolvedValueOnce({ kind: 'saved', sequence: 4, skippedMemberIds: [] })
      .mockResolvedValueOnce({ kind: 'conflict', sequence: 6, status: 'TENTATIVE' });
    const { onOpenChange, onSaved } = await renderModal(EVENT);
    typeTitle('Erste Änderung');
    await clickAndSettle(SAVE_AND_SEND);

    typeTitle('Zweite Änderung');
    await clickAndSettle('Speichern');

    expect(expectedSequences()).toEqual([3, 4]);
    expect(onOpenChange).not.toHaveBeenCalled();
    expect(onSaved).toHaveBeenCalledOnce();
    expect(toast.success).toHaveBeenCalledTimes(1);
  });
});

describe('EventModal: „Einladung senden“ nach gescheitertem Neuladen', () => {
  /** Speichert, ohne neu lesen zu können; danach hängt das Nachholen. */
  async function openSendWithHangingRead() {
    mockListEvents.mockRejectedValueOnce('weg');
    const pending = deferred<BandEvent[]>();
    const view = await renderModal();
    typeTitle('Gespeichert');
    await clickAndSettle(SAVE_AND_SEND);
    mockListEvents.mockReturnValue(pending.promise);
    await clickAndSettle('Einladung senden');
    const finish = async () => {
      await act(async () => {
        pending.resolve(savedRows());
        await pending.promise;
      });
      await tick();
    };
    return { ...view, finish };
  }

  it('sperrt, solange der Stand gelesen wird', async () => {
    const { finish } = await openSendWithHangingRead();

    expect(button('Einladung senden')).toBeDisabled();
    expect(button('Speichern...')).toBeDisabled();
    expect(button('Termin löschen')).toBeDisabled();

    await finish();
    expect(await screen.findByRole('alertdialog')).toHaveTextContent('Gespeichert');
  });

  it('weitergetippt, während gelesen wird: Hinweis statt Sendedialog', async () => {
    const { finish } = await openSendWithHangingRead();

    typeTitle('Gespeichert und mehr');
    await finish();

    expect(sendDialog()).not.toBeInTheDocument();
    expect(toast.warning).toHaveBeenLastCalledWith(TYPED_MEANWHILE);
    expect(button(SAVE_AND_SEND)).toBeEnabled();
  });
});

describe('EventModal: Versandstand im offenen Dialog', () => {
  async function saveAndClose(title: string) {
    typeTitle(title);
    await clickAndSettle(SAVE_AND_SEND);
    await closeSendDialog();
  }

  it('wird nach dem Speichern erneuert', async () => {
    await renderModal();
    mockGetEventSendStatus.mockResolvedValue(SENT);

    await saveAndClose('Neuer Titel');

    expect(button('Update senden')).toBeInTheDocument();
  });

  it('bleibt, wenn die Abfrage nach dem Speichern scheitert', async () => {
    mockGetEventSendStatus.mockResolvedValue(SENT);
    await renderModal();
    mockGetEventSendStatus.mockRejectedValue('weg');
    typeTitle('Neuer Titel');
    await clickAndSettle(SAVE_AND_SEND);
    await closeSendDialog();

    expect(button('Update senden')).toBeInTheDocument();
  });

  it('gilt für den Absage-Dialog als unbekannt, wenn die Abfrage scheitert', async () => {
    await renderModal();
    expect(cancelDialogProps.mock.lastCall?.[0]).toMatchObject({ sendStatus: NOT_SENT });
    mockGetEventSendStatus.mockRejectedValue('weg');

    await saveAndClose('Neuer Titel');

    expect(cancelDialogProps.mock.lastCall?.[0]).toMatchObject({ sendStatus: undefined });
  });

  it('kennt den Versand aus diesem Dialog, auch wenn die nächste Abfrage scheitert', async () => {
    await renderModal();
    await clickAndSettle('Einladung senden');
    mockGetEventSendStatus.mockResolvedValue(SENT);
    fireEvent.click(within(sendDialog()!).getByRole('button', { name: 'Senden' }));
    await waitFor(() => expect(sendDialog()).not.toBeInTheDocument());
    await tick();
    expect(button('Update senden')).toBeInTheDocument();

    mockGetEventSendStatus.mockRejectedValue('weg');
    await saveAndClose('Neuer Titel');

    expect(button('Update senden')).toBeInTheDocument();
  });
});

// D-38: Mitglied 3 wurde gelöscht, während der Termin offen war.
describe('EventModal: „Speichern und senden“ mit gelöschtem Teilnehmer (D-38)', () => {
  const SKIPPED = { kind: 'saved', sequence: 1, skippedMemberIds: [3] };
  const HINT = [
    'Termin gespeichert',
    {
      description: '1 Teilnehmer gibt es nicht mehr und wurde nicht übernommen.',
      duration: Infinity,
    },
  ];
  const recipientsButton = () => screen.getByRole('button', { name: /^Teilnehmer/ });

  it('öffnet den Sendedialog und gilt danach als unverändert', async () => {
    mockUpdateEvent.mockResolvedValue(SKIPPED);
    const { onOpenChange } = await renderModal(mockEvent, [1, 3]);
    typeTitle('Neuer Titel');

    await clickAndSettle(SAVE_AND_SEND);

    expect(sendDialog()).toBeInTheDocument();
    expect(vi.mocked(toast.warning).mock.calls).toEqual([HINT]);
    expect(cancelDialogProps.mock.lastCall?.[0]).toMatchObject({ eventMemberIds: [1] });
    await closeSendDialog();
    expect(recipientsButton()).toHaveTextContent('1 ausgewählt');
    expect(screen.queryByRole('button', { name: SAVE_AND_SEND })).not.toBeInTheDocument();
    fireEvent.click(button('Abbrechen'));
    expect(onOpenChange).toHaveBeenCalledWith(false);
  });

  it('weitergetippt: die Eingabe bleibt ungespeichert, nur der Gelöschte fällt weg', async () => {
    const pending = deferred<unknown>();
    mockUpdateEvent.mockReturnValue(pending.promise);
    await renderModal(mockEvent, [1, 3]);
    typeTitle('Abgeschickt');
    await clickAndSettle(SAVE_AND_SEND);

    typeTitle('Abgeschickt und mehr');
    await act(async () => {
      pending.resolve(SKIPPED);
      await pending.promise;
    });
    await tick();

    expect(sendDialog()).not.toBeInTheDocument();
    expect(toast.warning).toHaveBeenLastCalledWith(TYPED_MEANWHILE);
    expect(titleInput()).toHaveValue('Abgeschickt und mehr');
    expect(recipientsButton()).toHaveTextContent('1 ausgewählt');
    expect(button(SAVE_AND_SEND)).toBeEnabled();
    // Zurück auf den gespeicherten Stand: nichts mehr offen.
    typeTitle('Abgeschickt');
    expect(screen.queryByRole('button', { name: SAVE_AND_SEND })).not.toBeInTheDocument();
  });
});
